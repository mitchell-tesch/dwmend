//! Status bar — a thin always-on-top window per monitor that displays
//! workspace indicators and the focused window title.
//!
//! ## Why built-in
//!
//! Keeps it lightweight and simple. No separate process no WebView
//! dependency tree, and the same WM_PAINT model we already use for the
//! focus border overlay.
//!
//! ## Architecture
//!
//! * One dedicated thread owns N bar windows (one per monitor) and runs a
//!   `GetMessage` pump for all of them.
//! * Each bar window stores a per-monitor `BarSnapshot` in a `Mutex` and
//!   posts a `WM_USER + 1` message when the host updates it; the pump
//!   handler responds with `InvalidateRect` to force a redraw on the next
//!   `WM_PAINT`.
//! * Rendering is plain GDI: solid-color background, `DrawTextW` for the
//!   workspace numbers and focused title. No animation, no buttons (yet).
//! * The bar is `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST` so
//!   it never appears in Alt-Tab, never steals focus, and floats above
//!   normal windows. It is *not* click-through — `WS_EX_TRANSPARENT` would
//!   let clicks fall through to whatever's behind it, but the bar wants to
//!   eat clicks (and later use them for workspace switching).
//!
//! ## State sharing
//!
//! The host crate calls [`update`] whenever the focused window, focused
//! monitor, or workspace contents change. The function updates every bar's
//! snapshot, then posts a single message per bar so the pump thread handles
//! redraws on its own time — the host never blocks on GDI.

use color_eyre::Result;
use color_eyre::eyre::eyre;
use crossbeam_channel::{Sender, bounded};
use dwmend_platform::Rect;
use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM,
};
use windows::Win32::Globalization::{
    DATE_LONGDATE, DATE_SHORTDATE, ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx, GetLocaleInfoEx,
    GetTimeFormatEx, LOCALE_SSHORTTIME, TIME_FORMAT_FLAGS, TIME_NOSECONDS,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
    FW_NORMAL, FillRect, GetStockObject, HDC, HGDIOBJ, InvalidateRect, NULL_BRUSH, PAINTSTRUCT,
    PROOF_QUALITY, PS_SOLID, Rectangle, SRCCOPY, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_FRIENDLY_NAME,
    GAA_FLAG_SKIP_MULTICAST, GET_ADAPTERS_ADDRESSES_FLAGS, GetAdaptersAddresses,
    IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{ABN_POSCHANGED, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyWindow,
    DispatchMessageW, DrawIconEx, GetMessageW, HICON, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MSG,
    MSGFLT_ALLOW, PostMessageW, PostThreadMessageW, RegisterClassExW, RegisterWindowMessageW,
    SET_WINDOW_POS_FLAGS, SW_HIDE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SWP_NOACTIVATE, SetTimer,
    SetWindowPos, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_ACTIVATE, WM_CLOSE, WM_DESTROY,
    WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONUP, WM_MOUSEWHEEL, WM_PAINT, WM_QUIT, WM_TIMER,
    WM_USER, WM_WINDOWPOSCHANGED, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::commands::{Command, WorkspaceTarget};
use crate::ids::{MonitorId, WorkspaceId};
use crate::ui::appbar;
use crate::workspace::WorkspaceLayout;

/// Default bar height in pixels.
pub const DEFAULT_HEIGHT: i32 = 28;

/// Message we post to a bar window when its snapshot has been updated.
const WM_WTM_BAR_REFRESH: u32 = WM_USER + 1;

/// Thread message posted to the bar listener thread to request a monitor
/// topology sync. Bar HWNDs whose `monitor_id` is no longer in the
/// pending-specs list are destroyed; new HWNDs are created for every spec
/// without a current handle. The bar thread is the only place where the
/// listener `GetMessageW` lives, so we have to do this work there — not on
/// the host thread — to keep WM_PAINT routing intact.
const WM_WTM_BAR_SYNC: u32 = WM_USER + 2;

/// Thread message posted when the configured bar height changes. The bar
/// thread reads the new value from `HEIGHT` and `SetWindowPos`es every
/// live bar HWND to it (preserving x/y/width). Cached GDI resources are
/// dropped on the host side before the post so the next `WM_PAINT`
/// rebuilds with the new geometry. Used by the daemon's config-reload
/// path so a `[bar].height` edit takes effect without a daemon restart.
const WM_WTM_BAR_HEIGHT: u32 = WM_USER + 3;

/// Thread message posted when `bar_enabled` is toggled by a config reload.
/// The bar thread shows or hides every bar HWND to match `VISIBLE`.
const WM_WTM_BAR_VISIBILITY: u32 = WM_USER + 4;

/// Timer id used by every bar window to refresh the live clock once per
/// second. The timer is delivered as a `WM_TIMER` message; we re-format the
/// clock and invalidate the bar so the next `WM_PAINT` picks it up.
/// (The minute label updates implicitly; the cost of one full repaint per
/// second is microseconds of GDI and is amortised by DWM compositing.)
const TIMER_ID_CLOCK: usize = 1;

/// Per-monitor render state that the host writes and the bar thread reads.
///
/// `PartialEq` is intentional: `update` compares against the current stored
/// snapshot and skips the `PostMessage` + repaint when nothing changed.
/// Without this, fast-firing WinEvents (mouse hover, animations) produce a
/// flood of identical snapshots and the bar thread paints uselessly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarSnapshot {
    pub workspaces: Vec<WorkspaceState>,
    /// Layout of the workspace shown on the bar's monitor.
    pub layout: WorkspaceLayout,
    pub focused_title: String,
    /// The focused window's state, e.g. `floating`, drawn dimmed after the
    /// title. Empty for none.
    pub focused_tags: String,
    /// The focused window's `HICON` (the app's), or 0.
    pub focused_icon: isize,
    /// Optional indicator text shown right-aligned (e.g. " PAUSED ").
    pub right_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceState {
    pub id: u32,
    /// From `[general] workspace_names`, shown after the number.
    pub name: Option<String>,
    /// This is the workspace currently shown on the bar's monitor.
    pub is_active: bool,
    /// This workspace is visible on *some* monitor (could be this one).
    pub is_visible: bool,
    /// Workspace contains at least one managed window (helps users see
    /// which workspaces are "live" without switching to each one).
    pub has_windows: bool,
    /// A window here flashed for attention while the workspace is hidden.
    pub attention: bool,
}

/// A spec describing where a single bar lives.
#[derive(Debug, Clone)]
pub struct BarSpec {
    /// Stable monitor id — the host uses this to address `update` calls.
    pub monitor_id: String,
    /// Full screen bounds of the host monitor (in pixels).
    pub bounds: Rect,
}

/// Colors used by the bar. Background/border are GDI `COLORREF` triples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarColors {
    pub background: u32,
    pub foreground: u32,
    pub active_bg: u32,
    pub active_fg: u32,
    pub visible_outline: u32,
    pub dim_fg: u32,
    /// The app icon at the left of the bar.
    pub icon: u32,
    /// A hidden workspace's pill when one of its windows wants attention.
    pub attention: u32,
    pub attention_fg: u32,
}

impl Default for BarColors {
    fn default() -> Self {
        Self {
            background: rgb(0x1E, 0x1E, 0x2E),
            foreground: rgb(0xC0, 0xC0, 0xC0),
            active_bg: rgb(0x4F, 0xC3, 0xF7),
            active_fg: rgb(0x10, 0x10, 0x18),
            visible_outline: rgb(0x80, 0x80, 0x80),
            dim_fg: rgb(0x60, 0x60, 0x60),
            icon: rgb(0x4F, 0xC3, 0xF7),
            attention: rgb(0xF7, 0x63, 0x0C),
            attention_fg: rgb(0xFF, 0xFF, 0xFF),
        }
    }
}

/// Per-zone visibility toggles. Each zone collapses cleanly when off:
/// the surrounding zones reflow to occupy the freed space, so e.g.
/// disabling the network indicator pushes battery + clock further right
/// rather than leaving a gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarSegments {
    pub icon: bool,
    pub workspaces: bool,
    pub focused_title: bool,
    /// The focused window's icon, before its title.
    pub focused_icon: bool,
    /// The focused window's state (`floating`, …), after its title.
    pub window_state: bool,
    pub clock: bool,
    pub battery: bool,
    pub network: bool,
    pub volume: bool,
    /// CPU and memory use.
    pub system: bool,
    pub pause_indicator: bool,
    pub layout: bool,
}

impl BarSegments {
    const DEFAULT: Self = Self {
        icon: true,
        workspaces: true,
        focused_title: true,
        focused_icon: true,
        window_state: true,
        clock: true,
        battery: true,
        network: true,
        volume: true,
        system: true,
        pause_indicator: true,
        layout: false,
    };
}

impl Default for BarSegments {
    fn default() -> Self {
        Self::DEFAULT
    }
}

// ---- shared state ----------------------------------------------------------

/// One slot per monitor; lookup keyed by stable monitor id.
type BarMap = HashMap<String, BarHandle>;

struct BarHandle {
    /// HWND as `isize` so it's Send.
    hwnd: isize,
    /// Bounds of the monitor the bar sits at the top of.
    monitor: Rect,
    snapshot: Arc<Mutex<BarSnapshot>>,
    /// The text of the 1 Hz-updated segments (clock, volume, CPU and
    /// memory) at the last `WM_TIMER`-driven invalidate, empty before the
    /// first tick. The timer only repaints when it has changed.
    /// `WM_WTM_BAR_REFRESH` (event-driven repaints) bypasses this gate.
    last_live: Mutex<String>,
    /// Hit-test cache: each `(workspace_id, rect)` is the bounding box of
    /// a workspace pill from the most recent `draw_bar` pass. Stored here
    /// so `WM_LBUTTONUP` can map a click coordinate back to a workspace
    /// without re-running the layout maths. Empty until the first paint.
    pill_rects: Mutex<Vec<(u32, RECT)>>,
    /// Where the volume and the CPU/memory segments were last drawn, for
    /// clicks and scrolls.
    volume_rect: Mutex<Option<RECT>>,
    system_rect: Mutex<Option<RECT>>,
}

static BARS: OnceLock<Mutex<BarMap>> = OnceLock::new();
static COLORS: OnceLock<Mutex<BarColors>> = OnceLock::new();
/// Per-zone visibility, hot-swapped via [`set_segments`]. Defaults are
/// applied via `BarSegments::default()` if the host never calls the
/// setter (e.g. older binary linked against the new lib without an
/// updated config).
static SEGMENTS: Mutex<BarSegments> = Mutex::new(BarSegments::DEFAULT);
static HEIGHT: AtomicIsize = AtomicIsize::new(DEFAULT_HEIGHT as isize);
static LISTENER_TID: AtomicIsize = AtomicIsize::new(0);
/// Whether bars should be on screen. False after `bar_enabled = false` is
/// hot-reloaded; bar HWNDs stay alive (hidden) so re-enabling is instant.
static VISIBLE: AtomicBool = AtomicBool::new(true);
/// Whether bars may register as app bars yet. Off until the daemon's
/// startup scan has laid the windows out (see [`register_app_bars`]).
static APPBARS_ALLOWED: AtomicBool = AtomicBool::new(false);
/// The registered `TaskbarCreated` message: Explorer restarted and forgot
/// every app bar.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// Monitors whose bar is hidden because a full-screen window covers them.
static FULLSCREEN_MONITORS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// Pending spec list for the next WM_WTM_BAR_SYNC. The host writes,
/// the bar thread consumes.
static PENDING_SYNC: Mutex<Option<Vec<BarSpec>>> = Mutex::new(None);

/// Sender half of the daemon's command channel, published by
/// [`set_command_tx`] right after the daemon creates the channel. The bar
/// thread reads this when it dispatches a pill-click into a
/// [`Command::SwitchWorkspaceOnMonitor`]. None until the daemon
/// initialises it; clicks are silently ignored in that brief window so
/// the bar can't crash a half-bootstrapped daemon.
static CMD_TX: Mutex<Option<Sender<Command>>> = Mutex::new(None);

/// Cached GDI resources used by every `draw_bar` call. Without this cache,
/// each paint creates and destroys a font + 2 brushes + 1 pen — `CreateFontW`
/// alone runs the font-fallback selector on every invocation. With one bar
/// paint per second from the clock tick plus extra paints on every event,
/// that's significant pointless GDI churn.
///
/// There's one entry per `(height, dpi, colors)` in use, so bars on monitors
/// with different scaling don't evict each other. Changing the colours or
/// height clears it.
///
/// Resources are `isize` because GDI handles are `*mut c_void` (not `Send`)
/// but the values are pointer-sized integers we cast back at the use site.
struct BarResources {
    font: isize,            // HFONT
    bg_brush: isize,        // HBRUSH for bar background
    active_brush: isize,    // HBRUSH for the active workspace pill fill
    attention_brush: isize, // HBRUSH for a pill that wants attention
    visible_pen: isize,     // HPEN for the "visible on other monitor" outline
    key_height: i32,
    key_dpi: u32,
    key_colors: BarColors,
}

/// Most cache entries kept: one per monitor scaling in use, realistically.
const MAX_CACHED_RESOURCES: usize = 4;

static RESOURCES: Mutex<Vec<BarResources>> = Mutex::new(Vec::new());

/// Snapshot of the cached resource handles returned to `draw_bar` so it can
/// release the global cache lock before doing any GDI work. The handles
/// themselves remain owned by the cache; `draw_bar` must NOT `DeleteObject`
/// them.
#[derive(Clone, Copy)]
struct CachedHandles {
    font: isize,
    bg_brush: isize,
    active_brush: isize,
    attention_brush: isize,
    visible_pen: isize,
}

/// Return cached GDI handles for `(height, dpi, colors)`, creating them
/// lazily. `height` is the bar's height in physical pixels.
fn get_or_create_resources(height: i32, dpi: u32, colors: &BarColors) -> CachedHandles {
    let mut guard = RESOURCES.lock();
    if let Some(r) = guard
        .iter()
        .find(|r| r.key_height == height && r.key_dpi == dpi && r.key_colors == *colors)
    {
        return CachedHandles {
            font: r.font,
            bg_brush: r.bg_brush,
            active_brush: r.active_brush,
            attention_brush: r.attention_brush,
            visible_pen: r.visible_pen,
        };
    }
    if guard.len() >= MAX_CACHED_RESOURCES {
        delete_resources(guard.remove(0));
    }

    let px = |v: i32| dwmend_platform::dpi::scale(v, dpi);
    let mut face = utf16(b"Segoe UI Variable\0");
    // SAFETY: CreateFontW is a pure GDI allocator; null return is handled
    // implicitly because every consumer treats a null handle as a no-op.
    let font = unsafe {
        CreateFontW(
            (height - px(10)).max(px(12)), // height
            0,                             // width (0 = auto)
            0,                             // escapement
            0,                             // orientation
            FW_NORMAL.0 as i32,            // weight (FW_NORMAL = 400)
            0,                             // italic
            0,                             // underline
            0,                             // strikeout
            // windows-rs 0.62 made these typed newtypes; passing 0 means
            // "system default" for charset / out-precision / clip-precision
            // exactly as before.
            windows::Win32::Graphics::Gdi::FONT_CHARSET(0),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            PROOF_QUALITY, // quality (already a typed FONT_QUALITY)
            0,             // pitch & family
            PCWSTR(face.as_mut_ptr()),
        )
    };
    // SAFETY: CreateSolidBrush and CreatePen are pure GDI allocators.
    let bg_brush = unsafe { CreateSolidBrush(COLORREF(colors.background)) };
    let active_brush = unsafe { CreateSolidBrush(COLORREF(colors.active_bg)) };
    let attention_brush = unsafe { CreateSolidBrush(COLORREF(colors.attention)) };
    let visible_pen = unsafe { CreatePen(PS_SOLID, px(1), COLORREF(colors.visible_outline)) };

    let handles = CachedHandles {
        font: font.0 as isize,
        bg_brush: bg_brush.0 as isize,
        active_brush: active_brush.0 as isize,
        attention_brush: attention_brush.0 as isize,
        visible_pen: visible_pen.0 as isize,
    };
    guard.push(BarResources {
        font: handles.font,
        bg_brush: handles.bg_brush,
        active_brush: handles.active_brush,
        attention_brush: handles.attention_brush,
        visible_pen: handles.visible_pen,
        key_height: height,
        key_dpi: dpi,
        key_colors: *colors,
    });
    handles
}

/// Drop every cached GDI handle. Called from `stop` so the daemon doesn't
/// leak font/brush handles into a subsequent run (Windows reclaims on
/// process exit anyway, but explicit cleanup makes Application Verifier
/// happy and keeps the test harness leak-free).
fn drop_cached_resources() {
    for r in std::mem::take(&mut *RESOURCES.lock()) {
        delete_resources(r);
    }
}

fn delete_resources(r: BarResources) {
    // SAFETY: handles were produced by the GDI creators above and are
    // removed from the cache, so nothing uses them again.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(r.font as *mut _));
        let _ = DeleteObject(HGDIOBJ(r.bg_brush as *mut _));
        let _ = DeleteObject(HGDIOBJ(r.active_brush as *mut _));
        let _ = DeleteObject(HGDIOBJ(r.attention_brush as *mut _));
        let _ = DeleteObject(HGDIOBJ(r.visible_pen as *mut _));
    }
}

/// The app icon shown on the left of every bar, recoloured to
/// `BarColors::icon`, one per pixel size in use (monitors can differ in
/// scaling). The icons are owned: [`clear_bar_icons`] destroys them when
/// the colour changes. Draws hold this lock while using an icon, so one is
/// never destroyed mid-draw.
struct BarIcon {
    size: i32,
    color: u32,
    /// `HICON`, or 0 if it couldn't be made (the bar then has no icon).
    icon: isize,
}

static BAR_ICONS: Mutex<Vec<BarIcon>> = Mutex::new(Vec::new());

/// Draw the app icon at `size` px in `color`, making it on first use.
/// False if there's no icon to draw.
fn draw_bar_icon(hdc: HDC, x: i32, y: i32, size: i32, color: u32) -> bool {
    let mut icons = BAR_ICONS.lock();
    let icon = match icons.iter().find(|i| i.size == size && i.color == color) {
        Some(i) => i.icon,
        None => {
            // One per monitor scaling in use, realistically; drop the
            // oldest if bars keep changing size.
            if icons.len() >= MAX_CACHED_RESOURCES {
                dwmend_platform::icon::destroy(icons.remove(0).icon);
            }
            let icon = dwmend_platform::icon::tinted_app_icon(size, color).unwrap_or(0);
            icons.push(BarIcon { size, color, icon });
            icon
        }
    };
    if icon == 0 {
        return false;
    }
    // SAFETY: icon is a live HICON owned by BAR_ICONS, which stays locked
    // until the draw is done; hdc is the paint DC.
    let _ = unsafe {
        DrawIconEx(
            hdc,
            x,
            y,
            HICON(icon as *mut _),
            size,
            size,
            0,
            None,
            DI_NORMAL,
        )
    };
    true
}

/// Destroy every cached bar icon, e.g. when the icon colour changes.
fn clear_bar_icons() {
    for i in std::mem::take(&mut *BAR_ICONS.lock()) {
        dwmend_platform::icon::destroy(i.icon);
    }
}

// ---- public API ------------------------------------------------------------

/// Initialise the bar subsystem with one bar per `spec`. Subsequent calls to
/// [`refresh_monitors`] are how the host responds to display hot-plug events.
pub fn start(specs: Vec<BarSpec>, height: i32, colors: BarColors) -> Result<()> {
    HEIGHT.store(height.max(16) as isize, Ordering::SeqCst);
    let _ = BARS.set(Mutex::new(BarMap::new()));
    let _ = COLORS.set(Mutex::new(colors));

    let (init_tx, init_rx) = bounded::<std::result::Result<(), String>>(1);

    std::thread::Builder::new()
        .name("dwmend-bar".into())
        .spawn(move || run_bar_thread(specs, init_tx))
        .map_err(|e| eyre!("spawn dwmend-bar thread: {e}"))?;

    match init_rx
        .recv()
        .map_err(|_| eyre!("bar thread died during init"))?
    {
        Ok(()) => {
            tracing::info!(height, "status bar subsystem initialised");
            Ok(())
        }
        Err(e) => Err(eyre!("bar init failed: {e}")),
    }
}

/// Push a fresh snapshot to the bar bound to `monitor_id`. No-op if no such
/// bar exists (e.g. the monitor was hot-removed before this update fired).
///
/// Snapshots are deduplicated against the bar's current state: if the new
/// snapshot is byte-for-byte identical to what's already displayed, the
/// `PostMessage` (and the subsequent `WM_PAINT`) are skipped. This is the
/// second line of defense against runaway repaints — the first being
/// `events::handle` returning `false` for `LocationChanged` and similar.
pub fn update(monitor_id: &str, snapshot: BarSnapshot) {
    let Some(bars) = BARS.get() else { return };
    let bars = bars.lock();
    let Some(handle) = bars.get(monitor_id) else {
        return;
    };
    {
        let mut current = handle.snapshot.lock();
        if *current == snapshot {
            return; // identical → no repaint needed
        }
        *current = snapshot;
    }
    // Wake the bar thread; the WM_PAINT it triggers will read the snapshot.
    // SAFETY: hwnd is one of our own windows; posting a custom message is safe.
    unsafe {
        let _ = PostMessageW(
            Some(HWND(handle.hwnd as *mut _)),
            WM_WTM_BAR_REFRESH,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Cooperative shutdown — destroy every bar window and end the thread.
/// Waits up to a second for it, so the bars' app-bar space is handed back
/// to the work area before the process exits.
pub fn stop() {
    let tid = LISTENER_TID.load(Ordering::SeqCst) as u32;
    if tid == 0 {
        return;
    }
    // SAFETY: posting to a thread ID is always safe.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while LISTENER_TID.load(Ordering::SeqCst) != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether the bar thread is running (it only starts when the bar is
/// enabled, at launch or on a later config reload).
pub fn is_running() -> bool {
    LISTENER_TID.load(Ordering::SeqCst) != 0
}

/// Show or hide every bar, e.g. when `bar_enabled` is hot-reloaded. Bars
/// created later (a monitor plugged in) follow the same setting.
pub fn set_visible(visible: bool) {
    if VISIBLE.swap(visible, Ordering::SeqCst) == visible {
        return;
    }
    post_visibility_change();
}

/// Hide the bars on these monitors (stable ids), which are showing a
/// full-screen window, and show the rest again.
pub fn set_fullscreen_monitors(monitor_ids: BTreeSet<String>) {
    {
        let mut current = FULLSCREEN_MONITORS.lock();
        if *current == monitor_ids {
            return;
        }
        tracing::debug!(?monitor_ids, "bars hidden for full-screen windows");
        *current = monitor_ids;
    }
    post_visibility_change();
}

/// Let the bars register as app bars, now and whenever they're placed from
/// here on. Registering waits on Explorer, which then tells every app the
/// work area changed, so the daemon holds it back until its startup scan
/// has laid the windows out; until then [`layout_reserve`] leaves room for
/// the bars. Runs on the bar thread, without blocking the caller.
pub fn register_app_bars() {
    if !APPBARS_ALLOWED.swap(true, Ordering::SeqCst) {
        post_visibility_change();
    }
}

fn post_visibility_change() {
    let tid = LISTENER_TID.load(Ordering::SeqCst) as u32;
    if tid == 0 {
        return;
    }
    // SAFETY: posting to a thread ID is always safe.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_WTM_BAR_VISIBILITY, WPARAM(0), LPARAM(0));
    }
}

/// Replace the active theme colours. Drops the cached GDI brushes / pen
/// so the next paint reallocates with the new palette, then forces a
/// repaint of every bar so the change is immediately visible.
///
/// Called by the daemon on `[bar.colors]` config-reload. No-op if the
/// bar subsystem hasn't been started.
pub fn set_colors(new: BarColors) {
    let Some(slot) = COLORS.get() else { return };
    let icon_changed = {
        let mut g = slot.lock();
        if *g == new {
            return;
        }
        let changed = g.icon != new.icon;
        *g = new;
        changed
    };
    // Free the old brushes so `get_or_create_resources` rebuilds with
    // the new palette on the next paint. Without this, the existing
    // single-slot cache would happily reuse the *previous* colours.
    drop_cached_resources();
    if icon_changed {
        clear_bar_icons();
    }
    invalidate_all_bars();
    tracing::info!("bar colors updated");
}

/// Replace the active segment toggles. Hot-reloadable.
pub fn set_segments(new: BarSegments) {
    {
        let mut g = SEGMENTS.lock();
        if *g == new {
            return;
        }
        *g = new;
    }
    invalidate_all_bars();
    tracing::info!(?new, "bar segments updated");
}

/// Publish the daemon's command-channel sender so bar pill clicks can
/// drive workspace switches. The daemon calls this once during bootstrap,
/// after creating its `cmd_tx`. Calling more than once just replaces the
/// previously-stored sender, which is fine (the old one's only consumer
/// path was bar clicks).
pub fn set_command_tx(tx: Sender<Command>) {
    *CMD_TX.lock() = Some(tx);
}

/// Force an immediate repaint of every bar. Used after a state change
/// the bar's painters depend on (colours, segments) but which doesn't
/// flow through a per-monitor `BarSnapshot`.
fn invalidate_all_bars() {
    let Some(bars) = BARS.get() else { return };
    let bars = bars.lock();
    for handle in bars.values() {
        // SAFETY: hwnd is one of our own windows. WM_WTM_BAR_REFRESH is
        // routed to InvalidateRect by the bar's wnd_proc.
        unsafe {
            let _ = PostMessageW(
                Some(HWND(handle.hwnd as *mut _)),
                WM_WTM_BAR_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Reconcile the live bar set with `specs`. Any bar whose `monitor_id` is
/// not in `specs` has its HWND destroyed (so dead-monitor bars stop
/// floating around on the surviving display); any spec without a current
/// HWND gets a fresh one created at its bounds.
///
/// Posts a thread message to the bar listener; safe to call from any
/// thread. No-op if the bar subsystem hasn't been started.
pub fn sync_monitors(specs: Vec<BarSpec>) {
    let tid = LISTENER_TID.load(Ordering::SeqCst) as u32;
    if tid == 0 {
        return;
    }
    *PENDING_SYNC.lock() = Some(specs);
    // SAFETY: posting to a thread ID is always safe.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_WTM_BAR_SYNC, WPARAM(0), LPARAM(0));
    }
}

/// Apply a new bar height live, without a daemon restart.
///
/// Updates the shared `HEIGHT` slot, drops the cached GDI resources
/// (whose font/brush dimensions are keyed on the previous height), and
/// asks the bar listener thread to `SetWindowPos` every existing bar
/// HWND to the new height. The host crate is responsible for any
/// downstream consequences — recomposing `wm.gaps`, retiling, and
/// re-publishing toast specs that account for the new bar reservation.
///
/// No-op if the bar subsystem hasn't been started or the height is
/// unchanged.
pub fn set_height(new: i32) {
    let new = new.max(16) as isize;
    let prev = HEIGHT.swap(new, Ordering::SeqCst);
    if prev == new {
        return;
    }
    // GDI resources cache `key_height`; the next WM_PAINT will rebuild
    // them lazily once we drop the slot. Doing this from the host thread
    // is fine because `RESOURCES` is a plain `Mutex`.
    drop_cached_resources();

    let tid = LISTENER_TID.load(Ordering::SeqCst) as u32;
    if tid == 0 {
        // Subsystem not running; HEIGHT update is sufficient — the next
        // `start()` will pick it up.
        return;
    }
    // SAFETY: posting to a thread ID is always safe.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_WTM_BAR_HEIGHT, WPARAM(0), LPARAM(0));
    }
    tracing::info!(old = prev, new, "bar height updated");
}

// ---- bar thread ------------------------------------------------------------

fn run_bar_thread(specs: Vec<BarSpec>, init_tx: Sender<std::result::Result<(), String>>) {
    // SAFETY: GetCurrentThreadId is always safe.
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() } as isize;
    LISTENER_TID.store(tid, Ordering::SeqCst);
    // The volume segment talks to Core Audio from this thread.
    dwmend_platform::volume::init_thread();

    let class_name = utf16(b"DwmendStatusBar\0");

    // SAFETY: GetModuleHandleW(None) returns the current EXE.
    let hinst = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => HINSTANCE(h.0),
        Err(e) => {
            let _ = init_tx.send(Err(format!("GetModuleHandleW: {e}")));
            return;
        }
    };

    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        // Without an explicit hCursor the OS falls back to IDC_APPSTARTING
        // (the busy/spinner cursor) whenever the pointer hovers over the
        // bar. Load the standard arrow so the cursor stays normal.
        // SAFETY: LoadCursorW with HINSTANCE=NULL and IDC_ARROW returns a
        // shared system cursor handle owned by the OS — we never free it.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        ..Default::default()
    };
    // SAFETY: class fully initialised; class_name is null-terminated wstr.
    let class_atom = unsafe { RegisterClassExW(&class) };
    if class_atom == 0 {
        let _ = init_tx.send(Err("RegisterClassExW failed".into()));
        return;
    }

    let height = HEIGHT.load(Ordering::SeqCst) as i32;
    let class_name_ptr = class_name.as_ptr();
    // SAFETY: RegisterWindowMessageW takes a static, NUL-terminated name.
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED.store(taskbar_created, Ordering::SeqCst);
    let mut created = Vec::new();
    if let Some(bars) = BARS.get() {
        let mut bars = bars.lock();
        for spec in &specs {
            created.extend(create_bar_hwnd(
                &mut bars,
                spec,
                hinst,
                class_name_ptr,
                height,
            ));
        }
    }
    // Registering an app bar waits on Explorer: do it with the map unlocked.
    for (hwnd, monitor) in created {
        place_bar(
            hwnd,
            monitor,
            height,
            dwmend_platform::dpi::for_window(hwnd),
        );
    }

    let _ = init_tx.send(Ok(()));
    tracing::info!(count = specs.len(), "status bar thread started");

    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out-param; hwnd=None pumps all our bars.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break;
        }
        // Thread messages (msg.hwnd is null) we need to handle inline —
        // DispatchMessageW skips them.
        if msg.hwnd.0.is_null() {
            // Always read the latest configured height for these handlers —
            // the daemon may have called `set_height` between our startup
            // snapshot and this message, and using the captured local would
            // resize new bars to the OLD value.
            let cur_height = HEIGHT.load(Ordering::SeqCst) as i32;
            match msg.message {
                WM_WTM_BAR_SYNC => {
                    if let Some(specs) = PENDING_SYNC.lock().take() {
                        sync_bars_on_thread(&specs, hinst, class_name_ptr, cur_height);
                    }
                    continue;
                }
                WM_WTM_BAR_HEIGHT => {
                    resize_bars_on_thread(cur_height);
                    continue;
                }
                WM_WTM_BAR_VISIBILITY => {
                    apply_visibility_on_thread();
                    continue;
                }
                _ => {}
            }
        }
        // SAFETY: msg is populated.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Cleanup: give the bars' space back to the work area and destroy them.
    for hwnd in bar_hwnds() {
        appbar::forget(hwnd);
        // SAFETY: HWND from our own CreateWindow.
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    // Free the cached GDI font / brushes / pen so the daemon doesn't leak
    // them across a soft restart inside the same process (relevant for
    // tests and any future hot-restart path; on normal process exit the
    // OS reclaims everything anyway).
    drop_cached_resources();
    clear_bar_icons();
    LISTENER_TID.store(0, Ordering::SeqCst);
    tracing::info!("status bar thread exited");
}

/// Create a bar HWND for `spec` and insert a `BarHandle` into `bars`. Used
/// by both the initial startup pass and `sync_bars_on_thread`. Must run on
/// the bar listener thread so the new HWND's WM_PAINT routes back here.
/// Returns the window and its monitor's bounds for [`place_bar`], which the
/// caller runs once the map is unlocked.
fn create_bar_hwnd(
    bars: &mut BarMap,
    spec: &BarSpec,
    hinst: HINSTANCE,
    class_name_ptr: *const u16,
    height: i32,
) -> Option<(HWND, Rect)> {
    let ex = WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0);
    let class_name = PCWSTR(class_name_ptr);
    // SAFETY: class_name pointer outlives the call (kept alive on the bar
    // thread's stack); other parameters are constants or just-validated.
    let hwnd = unsafe {
        CreateWindowExW(
            ex,
            class_name,
            class_name,
            WS_POPUP,
            spec.bounds.x,
            spec.bounds.y,
            spec.bounds.w,
            height,
            None, // hWndParent — unparented top-level
            None, // hMenu — none
            Some(hinst),
            None,
        )
    };
    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => {
            tracing::error!(error = %e, monitor = %spec.monitor_id, "bar window creation failed");
            return None;
        }
    };
    // Let Explorer's restart broadcast through if DWMend runs elevated.
    // SAFETY: `hwnd` is our own window; the message id came from
    // RegisterWindowMessageW.
    let _ = unsafe {
        ChangeWindowMessageFilterEx(
            hwnd,
            TASKBAR_CREATED.load(Ordering::SeqCst),
            MSGFLT_ALLOW,
            None,
        )
    };
    let snapshot = Arc::new(Mutex::new(empty_snapshot()));
    bars.insert(
        spec.monitor_id.clone(),
        BarHandle {
            hwnd: hwnd.0 as isize,
            monitor: spec.bounds,
            snapshot,
            last_live: Mutex::new(String::new()),
            pill_rects: Mutex::new(Vec::new()),
            volume_rect: Mutex::new(None),
            system_rect: Mutex::new(None),
        },
    );
    // SAFETY: HWND from our own CreateWindow.
    if is_shown(&spec.monitor_id) {
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    }
    // 1 Hz clock tick; auto-killed by DestroyWindow.
    // SAFETY: hwnd valid; TIMERPROC=None routes to WM_TIMER.
    let _ = unsafe { SetTimer(Some(hwnd), TIMER_ID_CLOCK, 1000, None) };
    Some((hwnd, spec.bounds))
}

/// Put a bar at the top of `monitor`, `height` (at 100 % scaling) scaled
/// for `dpi`: registered as an app bar while bars are switched on (and
/// [`register_app_bars`] has allowed it), otherwise just moved there.
fn place_bar(hwnd: HWND, monitor: Rect, height: i32, dpi: u32) {
    let height = dwmend_platform::dpi::scale(height, dpi);
    if VISIBLE.load(Ordering::SeqCst) && APPBARS_ALLOWED.load(Ordering::SeqCst) {
        appbar::place(hwnd, monitor, height);
        return;
    }
    // SAFETY: hwnd is from our own CreateWindow; the flags are documented
    // constants.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            monitor.x,
            monitor.y,
            monitor.w,
            height,
            SET_WINDOW_POS_FLAGS(SWP_NOACTIVATE.0),
        )
    };
}

/// Every bar window, read under the map's lock and returned without it.
fn bar_hwnds() -> Vec<HWND> {
    BARS.get()
        .map(|bars| {
            bars.lock()
                .values()
                .map(|h| HWND(h.hwnd as *mut _))
                .collect()
        })
        .unwrap_or_default()
}

/// How many pixels at the top of `monitor_id`'s work area DWMend's layout
/// must leave for the bar itself: none when bars are off or the shell
/// already keeps the bar out of the work area (it's an app bar), and the
/// bar's height otherwise: registering failed (Explorer not running), or
/// the monitor's bar hasn't been created yet (just plugged in).
pub fn layout_reserve(monitor_id: &str, dpi: u32) -> i32 {
    if !is_running() || !VISIBLE.load(Ordering::SeqCst) {
        return 0;
    }
    let hwnd = BARS
        .get()
        .and_then(|bars| bars.lock().get(monitor_id).map(|h| h.hwnd));
    if hwnd.is_some_and(appbar::reserves) {
        0
    } else {
        dwmend_platform::dpi::scale(HEIGHT.load(Ordering::SeqCst) as i32, dpi)
    }
}

/// Reconcile the live BarMap with `specs`. Destroys any HWND whose
/// `monitor_id` is no longer in `specs`, then creates fresh HWNDs for any
/// spec without a current handle. Must run on the bar listener thread.
fn sync_bars_on_thread(
    specs: &[BarSpec],
    hinst: HINSTANCE,
    class_name_ptr: *const u16,
    height: i32,
) {
    let Some(bars) = BARS.get() else { return };
    // Map changes happen under the lock; the window and app-bar work after.
    let mut removed = Vec::new();
    let mut to_place = Vec::new();
    {
        let mut bars = bars.lock();
        let wanted: std::collections::HashSet<&str> =
            specs.iter().map(|s| s.monitor_id.as_str()).collect();

        // 1. Drop bars for monitors no longer present.
        let stale: Vec<String> = bars
            .keys()
            .filter(|k| !wanted.contains(k.as_str()))
            .cloned()
            .collect();
        for mid in stale {
            if let Some(handle) = bars.remove(&mid) {
                removed.push((mid, HWND(handle.hwnd as *mut _)));
            }
        }

        // 2. Create bars for new monitors AND reposition surviving bars.
        //    The reposition pass matters because Windows can shift a
        //    surviving monitor's bounds after an unplug (e.g. a secondary
        //    monitor at (3440, 624) often relocates to (0, 0) once it is the
        //    only display). Without this, the bar HWND stays pinned at the
        //    pre-unplug coordinates and the user sees it "disappear" because
        //    it's now off-screen.
        for spec in specs {
            if let Some(handle) = bars.get_mut(&spec.monitor_id) {
                handle.monitor = spec.bounds;
                to_place.push((HWND(handle.hwnd as *mut _), spec.bounds));
            } else if let Some(created) =
                create_bar_hwnd(&mut bars, spec, hinst, class_name_ptr, height)
            {
                tracing::info!(monitor = %spec.monitor_id, "bar HWND created (monitor added)");
                to_place.push(created);
            }
        }
    }

    for (mid, hwnd) in removed {
        appbar::forget(hwnd);
        // SAFETY: HWND from our own CreateWindow.
        let _ = unsafe { DestroyWindow(hwnd) };
        tracing::info!(monitor = %mid, "bar HWND destroyed (monitor removed)");
    }
    for (hwnd, monitor) in to_place {
        place_bar(
            hwnd,
            monitor,
            height,
            dwmend_platform::dpi::for_window(hwnd),
        );
    }
    // The OS sometimes hides top-most windows during a topology change;
    // show each bar again unless it's meant to be hidden.
    apply_visibility_on_thread();
}

/// Resize every bar to `height`, at the top of its monitor. Called from the
/// bar listener thread in response to a `WM_WTM_BAR_HEIGHT` posted by
/// [`set_height`].
fn resize_bars_on_thread(height: i32) {
    let Some(bars) = BARS.get() else { return };
    let targets: Vec<(HWND, Rect)> = bars
        .lock()
        .values()
        .map(|h| (HWND(h.hwnd as *mut _), h.monitor))
        .collect();
    for (hwnd, monitor) in targets {
        place_bar(
            hwnd,
            monitor,
            height,
            dwmend_platform::dpi::for_window(hwnd),
        );
        // Force a repaint so the new height is filled even if the OS
        // didn't deliver an automatic WM_PAINT for the resize (it
        // sometimes elides them when only one dimension changes).
        // SAFETY: hwnd is from our own CreateWindow.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// Show or hide every bar HWND to match `VISIBLE` and the monitors hidden
/// for a full-screen window, registering or removing the app bars as bars
/// are switched on or off. (A bar hidden for a full-screen window stays
/// registered, so the layout doesn't reflow.) Runs on the bar thread in
/// response to `WM_WTM_BAR_VISIBILITY` posted by [`set_visible`] or
/// [`set_fullscreen_monitors`].
fn apply_visibility_on_thread() {
    let Some(bars) = BARS.get() else { return };
    let targets: Vec<(HWND, Rect, bool)> = bars
        .lock()
        .iter()
        .map(|(mid, h)| (HWND(h.hwnd as *mut _), h.monitor, is_shown(mid)))
        .collect();
    let on = VISIBLE.load(Ordering::SeqCst);
    let height = HEIGHT.load(Ordering::SeqCst) as i32;
    for (hwnd, monitor, shown) in targets {
        if !on {
            appbar::remove(hwnd);
        } else if !appbar::reserves(hwnd.0 as isize) {
            place_bar(
                hwnd,
                monitor,
                height,
                dwmend_platform::dpi::for_window(hwnd),
            );
        }
        let cmd = if shown { SW_SHOWNOACTIVATE } else { SW_HIDE };
        // SAFETY: hwnd is from our own CreateWindow.
        let _ = unsafe { ShowWindow(hwnd, cmd) };
    }
}

/// Whether the bar on `monitor_id` should be on screen.
fn is_shown(monitor_id: &str) -> bool {
    VISIBLE.load(Ordering::SeqCst) && !FULLSCREEN_MONITORS.lock().contains(monitor_id)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // A close request aimed at a bar must not destroy it; the display
        // listener turns it into a daemon shutdown (`dwmend_platform::shutdown`).
        WM_CLOSE => LRESULT(0),
        // The taskbar or another app bar moved: the shell may want this bar
        // elsewhere.
        appbar::CALLBACK => {
            if wparam.0 as u32 == ABN_POSCHANGED && VISIBLE.load(Ordering::SeqCst) {
                appbar::reposition(hwnd);
            }
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::SeqCst) => {
            if VISIBLE.load(Ordering::SeqCst) {
                tracing::info!("re-registering the bar as an app bar after Explorer restarted");
                appbar::reregister(hwnd);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            appbar::notify(hwnd, true);
            // SAFETY: DefWindowProcW is the documented fallback handler.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_WINDOWPOSCHANGED => {
            appbar::notify(hwnd, false);
            // SAFETY: DefWindowProcW is the documented fallback handler.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_DPICHANGED => {
            // The monitor's scaling changed: resize the bar for it (ignoring
            // the rect Windows suggests; the bar's place is the shell's
            // call) and have the daemon re-read the monitors, so gaps and
            // toasts follow.
            let dpi = (wparam.0 & 0xFFFF) as u32;
            let monitor = BARS.get().and_then(|bars| {
                bars.lock()
                    .values()
                    .find(|h| h.hwnd == hwnd.0 as isize)
                    .map(|h| h.monitor)
            });
            if let Some(monitor) = monitor {
                tracing::info!(dpi, "bar monitor scaling changed");
                place_bar(hwnd, monitor, HEIGHT.load(Ordering::SeqCst) as i32, dpi);
                // SAFETY: HWND from our own CreateWindow.
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            dwmend_platform::display_change::notify_changed();
            LRESULT(0)
        }
        WM_WTM_BAR_REFRESH => {
            // bErase=FALSE — our WM_PAINT handler fills every pixel via the
            // double-buffer, so we don't want the OS to wipe the bar first
            // (which is what produces flicker between snapshots).
            // SAFETY: HWND from our own CreateWindow.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            // 1 Hz clock tick (TIMER_ID_CLOCK is the only timer on this window).
            // Skip the invalidate when the displayed clock text hasn't
            // changed, which with the usual formats is all but once a
            // minute. Without this guard each timer tick triggered a full
            // bar repaint (~60× more GDI work than necessary, multiplied
            // by every connected monitor).
            //
            // `WM_WTM_BAR_REFRESH` is the event-driven path and is left
            // unconditional so live state changes (workspace switch, focus
            // move, pause toggle) still repaint immediately.
            let text = live_text();
            let needs_paint = if let Some(bars) = BARS.get() {
                let bars = bars.lock();
                bars.values()
                    .find(|h| h.hwnd == hwnd.0 as isize)
                    .map(|h| {
                        let mut last = h.last_live.lock();
                        let changed = *last != text;
                        *last = text;
                        changed
                    })
                    // Unknown bar HWND — should never happen while a
                    // timer is firing on it, but be conservative and
                    // invalidate so the user never sees a stuck clock.
                    .unwrap_or(true)
            } else {
                true
            };
            if needs_paint {
                // SAFETY: HWND from our own CreateWindow.
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            // Tell the OS we've handled background erasing. Returning a
            // non-zero LRESULT suppresses the default WM_ERASEBKGND that
            // would otherwise fill the client area with the (unset) class
            // brush — the exact flicker the user reported.
            LRESULT(1)
        }
        WM_PAINT => {
            // SAFETY: hwnd is valid; PAINTSTRUCT is a valid out-param.
            unsafe { handle_paint(hwnd) };
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // Left-click on a workspace pill switches the workspace
            // SHOWN ON THE BAR'S MONITOR (not the focused one). Clicks
            // outside the pill row are silently ignored.
            //
            // lparam encodes the click point as two i16's packed into
            // its low DWORD: low word = x, high word = y, both
            // client-relative. We sign-extend through `i16` so a click
            // on a multi-monitor virtual desktop with negative coords
            // still hit-tests correctly (defensive — bar windows live in
            // the positive client space, but cheap insurance).
            let lo = lparam.0 as i32;
            let x = (lo & 0xFFFF) as i16 as i32;
            let y = ((lo >> 16) & 0xFFFF) as i16 as i32;
            handle_click(hwnd, x, y);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // The high word of wParam is the signed wheel delta; lParam
            // holds the pointer's screen coordinates.
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let lo = lparam.0 as i32;
            let sx = (lo & 0xFFFF) as i16 as i32;
            let sy = ((lo >> 16) & 0xFFFF) as i16 as i32;
            handle_scroll(hwnd, sx, sy, delta);
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        // SAFETY: DefWindowProcW is the documented fallback handler.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe fn handle_paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: hwnd valid; ps is a valid out-param.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_invalid() {
        return;
    }

    // Read snapshot for this bar.
    let snapshot = lookup_snapshot(hwnd);
    let colors = COLORS.get().map(|m| *m.lock()).unwrap_or_default();
    let dpi = dwmend_platform::dpi::for_window(hwnd);

    // Collected by `draw_bar` and stashed back into the BarHandle so
    // `WM_LBUTTONUP` can hit-test against it. Stays empty in the rare
    // path where every paint attempt fails (DC creation OOM etc.) so a
    // click during that frame just no-ops.
    let mut hits = Hits::default();

    // Double-buffer: render to an off-screen memory DC, then BitBlt the
    // entire result onto the window DC. Without this, the user sees the
    // background fill on the screen DC for one frame before the text /
    // pills come in on top — visible as a 1 Hz flash at the clock tick.
    let width = ps.rcPaint.right - ps.rcPaint.left;
    let height = ps.rcPaint.bottom - ps.rcPaint.top;
    if width > 0 && height > 0 {
        // SAFETY: hdc is valid (from BeginPaint).
        let mem_dc = unsafe { CreateCompatibleDC(Some(hdc)) };
        let mem_bmp = unsafe { CreateCompatibleBitmap(hdc, width, height) };
        if !mem_dc.is_invalid() && !mem_bmp.is_invalid() {
            // SAFETY: mem_dc and mem_bmp are valid; old object is the default
            // 1x1 monochrome bitmap that always exists on a memory DC.
            let old_bmp = unsafe { SelectObject(mem_dc, HGDIOBJ(mem_bmp.0)) };
            // Memory DC's origin is (0,0); use a rect of the same size.
            let mem_rc = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            // SAFETY: mem_dc valid; geometry derived from the paint clip.
            // Pill rects come back in mem_dc-local coords; since we always
            // invalidate the whole bar, ps.rcPaint = mem_rc = bar client
            // rect, so these coords are already client-space — no
            // translation needed before storing.
            hits = unsafe { draw_bar(mem_dc, mem_rc, &snapshot, &colors, dpi) };
            // Atomically copy the finished bar onto the screen.
            // SAFETY: both DCs valid; src/dst rects match.
            let _ = unsafe {
                BitBlt(
                    hdc,
                    ps.rcPaint.left,
                    ps.rcPaint.top,
                    width,
                    height,
                    Some(mem_dc),
                    0,
                    0,
                    SRCCOPY,
                )
            };
            // SAFETY: restore default bitmap before destroying the DC; safe
            // even if old_bmp is null (SelectObject just no-ops).
            unsafe {
                SelectObject(mem_dc, old_bmp);
                let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
                let _ = DeleteDC(mem_dc);
            }
        } else {
            // Couldn't allocate the memory DC — fall back to painting
            // directly. Loses double-buffering for this frame but still draws.
            // SAFETY: hdc valid; geometry comes from the PAINTSTRUCT clip.
            // ps.rcPaint is bar-client space; rects returned here are
            // already in client coords for the WM_LBUTTONUP hit test.
            hits = unsafe { draw_bar(hdc, ps.rcPaint, &snapshot, &colors, dpi) };
            // Clean up whichever handle was created.
            if !mem_dc.is_invalid() {
                // SAFETY: mem_dc was created by CreateCompatibleDC.
                let _ = unsafe { DeleteDC(mem_dc) };
            }
            if !mem_bmp.is_invalid() {
                // SAFETY: mem_bmp was created by CreateCompatibleBitmap.
                let _ = unsafe { DeleteObject(HGDIOBJ(mem_bmp.0)) };
            }
        }
    }

    // Stash pill rects for `WM_LBUTTONUP` hit-testing. Done OUTSIDE the
    // GDI path so a panic in painting can't poison the cached rects.
    if let Some(bars) = BARS.get() {
        let bars = bars.lock();
        if let Some(handle) = bars.values().find(|h| h.hwnd == hwnd.0 as isize) {
            *handle.pill_rects.lock() = hits.pills;
            *handle.volume_rect.lock() = hits.volume;
            *handle.system_rect.lock() = hits.system;
        }
    }

    // SAFETY: hwnd valid; ps is the same struct from BeginPaint.
    let _ = unsafe { EndPaint(hwnd, &ps) };
}

fn lookup_snapshot(hwnd: HWND) -> BarSnapshot {
    let key = hwnd.0 as isize;
    let Some(bars) = BARS.get() else {
        return empty_snapshot();
    };
    let bars = bars.lock();
    for handle in bars.values() {
        if handle.hwnd == key {
            return handle.snapshot.lock().clone();
        }
    }
    empty_snapshot()
}

fn empty_snapshot() -> BarSnapshot {
    BarSnapshot {
        workspaces: Vec::new(),
        layout: WorkspaceLayout::Dwindle,
        focused_title: String::new(),
        focused_tags: String::new(),
        focused_icon: 0,
        right_label: None,
    }
}

/// Hit-test a `(x, y)` click against the cached pill rects of the bar
/// at `hwnd`, dispatching `Command::SwitchWorkspaceOnMonitor` for the
/// match (if any). No-op when:
/// * the click misses every pill;
/// * the bar's monitor isn't tracked (never happens in practice but
///   defensive against bar destruction races);
/// * the daemon hasn't published its `cmd_tx` yet (bootstrap window).
///
/// We extract the data we need under the BARS lock, then drop both
/// locks before sending on the channel — a slow daemon can't stall the
/// bar's message pump even if the channel filled.
fn handle_pill_click(hwnd: HWND, x: i32, y: i32) {
    let key = hwnd.0 as isize;
    let click = {
        let Some(bars) = BARS.get() else { return };
        let bars = bars.lock();
        let Some((mid, handle)) = bars.iter().find(|(_, h)| h.hwnd == key) else {
            return;
        };
        let pills = handle.pill_rects.lock();
        pills
            .iter()
            .find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
            .map(|(ws_id, _)| (*ws_id, mid.clone()))
    };
    let Some((ws_id, monitor_id)) = click else {
        return;
    };
    send_command(Command::SwitchWorkspaceOnMonitor(
        WorkspaceTarget::Number(WorkspaceId(ws_id)),
        MonitorId(monitor_id),
    ));
}

/// Hand a bar click or scroll to the daemon. A no-op until the daemon has
/// published its command channel.
fn send_command(cmd: Command) {
    let tx = CMD_TX.lock().clone();
    if let Some(tx) = tx
        && let Err(e) = tx.try_send(cmd)
    {
        tracing::warn!(error = %e, "bar: cmd_tx send failed");
    }
}

/// Wheel movement not yet turned into a workspace step: touchpads send
/// fractions of a notch.
static WHEEL_REMAINDER: AtomicI32 = AtomicI32::new(0);

/// Scrolling over a bar cycles the workspaces on that bar's monitor, one
/// per notch: down for the next, up for the previous (as in i3bar).
fn handle_wheel(hwnd: HWND, delta: i32) {
    let (remainder, steps) = wheel_steps(WHEEL_REMAINDER.load(Ordering::Relaxed), delta);
    WHEEL_REMAINDER.store(remainder, Ordering::Relaxed);
    if steps == 0 {
        return;
    }
    let key = hwnd.0 as isize;
    let monitor_id = BARS.get().and_then(|bars| {
        bars.lock()
            .iter()
            .find(|(_, h)| h.hwnd == key)
            .map(|(mid, _)| mid.clone())
    });
    let Some(monitor_id) = monitor_id else { return };
    let target = if steps > 0 {
        WorkspaceTarget::Prev
    } else {
        WorkspaceTarget::Next
    };
    for _ in 0..steps.unsigned_abs() {
        send_command(Command::SwitchWorkspaceOnMonitor(
            target,
            MonitorId(monitor_id.clone()),
        ));
    }
}

/// Add `delta` (`WM_MOUSEWHEEL` units, positive away from the user) to the
/// carried-over `remainder`: whole notches to act on, and what's left.
fn wheel_steps(remainder: i32, delta: i32) -> (i32, i32) {
    const NOTCH: i32 = 120; // WHEEL_DELTA
    let total = remainder + delta;
    (total % NOTCH, total / NOTCH)
}

/// Clickable segments on the right of the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Segment {
    Volume,
    System,
}

/// Where `draw_bar` put the things that take clicks.
#[derive(Default)]
struct Hits {
    pills: Vec<(u32, RECT)>,
    volume: Option<RECT>,
    system: Option<RECT>,
}

fn contains(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// The segment under client point `(x, y)` of bar `hwnd`, if any.
fn segment_at(hwnd: HWND, x: i32, y: i32) -> Option<Segment> {
    let bars = BARS.get()?.lock();
    let handle = bars.values().find(|h| h.hwnd == hwnd.0 as isize)?;
    if handle
        .volume_rect
        .lock()
        .is_some_and(|r| contains(&r, x, y))
    {
        return Some(Segment::Volume);
    }
    if handle
        .system_rect
        .lock()
        .is_some_and(|r| contains(&r, x, y))
    {
        return Some(Segment::System);
    }
    None
}

/// A left click: mute on the volume, Task Manager on CPU/memory, or a
/// workspace switch on a pill.
fn handle_click(hwnd: HWND, x: i32, y: i32) {
    match segment_at(hwnd, x, y) {
        Some(Segment::Volume) => {
            let volume = dwmend_platform::volume::toggle_mute();
            volume_changed(volume);
        }
        Some(Segment::System) => {
            // SAFETY: static NUL-terminated strings; no parent window.
            unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    w!("taskmgr.exe"),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                )
            };
        }
        None => handle_pill_click(hwnd, x, y),
    }
}

/// Wheel movement over the volume not yet turned into a step.
static VOLUME_WHEEL_REMAINDER: AtomicI32 = AtomicI32::new(0);

/// Volume change per wheel notch, in percentage points.
const VOLUME_STEP: i32 = 2;

/// A scroll at screen point `(sx, sy)`: the volume over the volume
/// segment, the workspace anywhere else.
fn handle_scroll(hwnd: HWND, sx: i32, sy: i32, delta: i32) {
    let mut pt = POINT { x: sx, y: sy };
    // SAFETY: hwnd is our bar; pt is a valid in/out param.
    let _ = unsafe { ScreenToClient(hwnd, &mut pt) };
    if segment_at(hwnd, pt.x, pt.y) != Some(Segment::Volume) {
        handle_wheel(hwnd, delta);
        return;
    }
    let (remainder, steps) = wheel_steps(VOLUME_WHEEL_REMAINDER.load(Ordering::Relaxed), delta);
    VOLUME_WHEEL_REMAINDER.store(remainder, Ordering::Relaxed);
    if steps != 0 {
        let volume = dwmend_platform::volume::change(steps * VOLUME_STEP);
        volume_changed(volume);
    }
}

/// Show a volume DWMend just set on every bar, without waiting for the
/// next tick.
fn volume_changed(volume: Option<dwmend_platform::volume::Volume>) {
    LIVE.lock().volume = Some((Instant::now(), volume));
    invalidate_all_bars();
}

// ---- 1 Hz segments ----------------------------------------------------------

/// The latest volume, CPU and memory readings, shared by every bar (they
/// all paint on the bar thread). Volume is re-read at most every
/// [`VOLUME_TTL`], so several bars ticking together ask once; CPU and
/// memory every [`SYSTEM_INTERVAL`], CPU use being the busy share since
/// the previous sample.
struct LiveCache {
    volume: Option<(Instant, Option<dwmend_platform::volume::Volume>)>,
    cpu_sample: Option<(Instant, dwmend_platform::sysinfo::CpuTimes)>,
    cpu: Option<u8>,
    memory: Option<u8>,
}

static LIVE: Mutex<LiveCache> = Mutex::new(LiveCache {
    volume: None,
    cpu_sample: None,
    cpu: None,
    memory: None,
});

const VOLUME_TTL: Duration = Duration::from_millis(500);
const SYSTEM_INTERVAL: Duration = Duration::from_secs(2);

/// The volume segment's text, or `None` with no output device.
fn volume_text() -> Option<String> {
    let mut live = LIVE.lock();
    let volume = match live.volume {
        Some((at, v)) if at.elapsed() < VOLUME_TTL => v,
        _ => {
            let v = dwmend_platform::volume::get();
            live.volume = Some((Instant::now(), v));
            v
        }
    }?;
    let glyph = match (volume.muted, volume.percent) {
        (true, _) => '\u{1F507}',        // speaker with a cancellation stroke
        (false, 0..=32) => '\u{1F508}',  // speaker
        (false, 33..=65) => '\u{1F509}', // speaker with one sound wave
        _ => '\u{1F50A}',                // speaker with three sound waves
    };
    Some(format!("{glyph} {}%", volume.percent))
}

/// The CPU and memory segment's text.
fn system_text() -> Option<String> {
    let mut live = LIVE.lock();
    if live
        .cpu_sample
        .is_none_or(|(at, _)| at.elapsed() >= SYSTEM_INTERVAL)
    {
        let now = dwmend_platform::sysinfo::cpu_times();
        if let (Some((_, earlier)), Some(later)) = (live.cpu_sample, now) {
            live.cpu = Some(dwmend_platform::sysinfo::cpu_percent(earlier, later));
        }
        live.cpu_sample = now.map(|t| (Instant::now(), t));
        live.memory = dwmend_platform::sysinfo::memory_percent();
    }
    // CPU use needs two samples; until then only memory shows.
    match (live.cpu, live.memory) {
        (Some(cpu), Some(mem)) => Some(format!("CPU {cpu}%  RAM {mem}%")),
        (None, Some(mem)) => Some(format!("RAM {mem}%")),
        (Some(cpu), None) => Some(format!("CPU {cpu}%")),
        (None, None) => None,
    }
}

/// Everything the 1 Hz timer may need to repaint for: a bar repaints only
/// when this changes.
fn live_text() -> String {
    let segments = *SEGMENTS.lock();
    let mut text = String::new();
    if segments.clock {
        text.push_str(&clock_text());
    }
    if segments.volume {
        text.push('|');
        text.push_str(&volume_text().unwrap_or_default());
    }
    if segments.system {
        text.push('|');
        text.push_str(&system_text().unwrap_or_default());
    }
    text
}

/// A pill's text: the workspace number, and its name if it has one.
fn pill_label(ws: &WorkspaceState) -> String {
    match &ws.name {
        Some(name) => format!("{} {name}", ws.id),
        None => ws.id.to_string(),
    }
}

/// dwm-style layout symbol shown after the pills.
fn layout_tag(layout: WorkspaceLayout) -> &'static str {
    match layout {
        WorkspaceLayout::Dwindle => "[\\]",
        WorkspaceLayout::Spiral => "[@]",
        WorkspaceLayout::Monocle => "[M]",
    }
}

unsafe fn draw_bar(hdc: HDC, rc: RECT, snap: &BarSnapshot, colors: &BarColors, dpi: u32) -> Hits {
    // Paddings are sizes at 100 % scaling; the bar's height is already in
    // physical pixels for its monitor.
    let px = |v: i32| dwmend_platform::dpi::scale(v, dpi);
    // Resolve cached GDI handles for the current (height, dpi, colors). On
    // the first paint after startup (or after a config reload that changed
    // colors) this allocates; thereafter it's a lookup.
    let res = get_or_create_resources(rc.bottom - rc.top, dpi, colors);

    // Snapshot segment toggles once for the whole paint so a concurrent
    // `set_segments` mid-frame can't make the layout inconsistent (e.g.
    // measure the clock width then skip drawing it).
    let segments = *SEGMENTS.lock();

    // Background fill — reuses the cached brush. FillRect does not consume
    // the brush handle, so the next paint reuses the same one.
    // SAFETY: bg_brush came from CreateSolidBrush and is alive until the
    // cache is invalidated or `drop_cached_resources` runs.
    let _ = unsafe {
        FillRect(
            hdc,
            &rc,
            windows::Win32::Graphics::Gdi::HBRUSH(res.bg_brush as *mut _),
        )
    };

    // Select the cached font for all text draws. Old font is restored at
    // the end of this function; we deliberately do NOT DeleteObject the
    // cached font — the cache owns it.
    // SAFETY: font handle is alive (see above).
    let old_font = unsafe { SelectObject(hdc, HGDIOBJ(res.font as *mut _)) };
    unsafe {
        SetBkMode(hdc, TRANSPARENT);
    }

    // ---- app icon (very left) ----
    // Sits flush left with a small inset, vertically centred. Icon size
    // tracks the bar height so a taller bar gets a proportionally larger
    // logo. We load (with `LR_SHARED`) on the first paint and cache the
    // handle for the rest of the session.
    let icon_pad_left = px(6);
    let icon_pad_right = px(6);
    let bar_inner_h = rc.bottom - rc.top;
    let icon_size = (bar_inner_h - px(8)).clamp(px(16), px(32));
    let icon_zone_left = rc.left + icon_pad_left;
    let icon_zone_right = if !segments.icon {
        // Segment off — pills start flush left so disabling the icon
        // doesn't leave dead space.
        rc.left
    } else if draw_bar_icon(
        hdc,
        icon_zone_left,
        rc.top + (bar_inner_h - icon_size) / 2,
        icon_size,
        colors.icon,
    ) {
        icon_zone_left + icon_size + icon_pad_right
    } else {
        // Fall back to the pre-icon layout so the bar still works if the
        // resource is missing for any reason (e.g. EXE was stripped).
        rc.left
    };

    // ---- workspace pills (left side) ----
    // Pill spans the full bar height — no top/bottom inset — with a small
    // horizontal padding so adjacent pills don't touch.
    let pill_w = (rc.bottom - rc.top) - px(6);
    let mut x = icon_zone_right;
    // Hit-test cache built up alongside the visual paint so the wnd_proc
    // can route `WM_LBUTTONUP` to the correct workspace without re-running
    // any layout maths. Always returned, even when `segments.workspaces`
    // is off (in which case it's empty and clicks are ignored).
    let mut pill_hits: Vec<(u32, RECT)> = Vec::with_capacity(snap.workspaces.len());
    if segments.workspaces {
        for ws in &snap.workspaces {
            let label = pill_label(ws);
            // Named pills widen to fit; numbers alone stay square.
            let width = if ws.name.is_some() {
                pill_w.max(measure_text(hdc, &label) + px(16))
            } else {
                pill_w
            };
            let pill = RECT {
                left: x,
                top: rc.top,
                right: x + width,
                bottom: rc.bottom,
            };
            pill_hits.push((ws.id, pill));
            // Decide background treatment + text colour for this pill.
            let text_color = if ws.is_active {
                // SAFETY: active_brush owned by cache.
                let _ = unsafe {
                    FillRect(
                        hdc,
                        &pill,
                        windows::Win32::Graphics::Gdi::HBRUSH(res.active_brush as *mut _),
                    )
                };
                colors.active_fg
            } else if ws.attention {
                // SAFETY: attention_brush owned by cache.
                let _ = unsafe {
                    FillRect(
                        hdc,
                        &pill,
                        windows::Win32::Graphics::Gdi::HBRUSH(res.attention_brush as *mut _),
                    )
                };
                colors.attention_fg
            } else if ws.is_visible {
                // Outline the workspace shown on another monitor. Stock
                // NULL_BRUSH keeps the interior transparent so the bar shows
                // through. Pen is cached; null brush is a stock object we
                // never own.
                // SAFETY: visible_pen owned by cache.
                let old_pen = unsafe { SelectObject(hdc, HGDIOBJ(res.visible_pen as *mut _)) };
                let null_brush = unsafe { GetStockObject(NULL_BRUSH) };
                let old_brush = unsafe { SelectObject(hdc, null_brush) };
                let _ = unsafe { Rectangle(hdc, pill.left, pill.top, pill.right, pill.bottom) };
                unsafe { SelectObject(hdc, old_brush) };
                unsafe { SelectObject(hdc, old_pen) };
                colors.foreground
            } else if ws.has_windows {
                colors.foreground
            } else {
                colors.dim_fg
            };

            // SAFETY: hdc valid and font is selected for the whole draw_bar call.
            unsafe { draw_centered_text(hdc, pill, &label, text_color, DRAW_TEXT_FORMAT(0)) };

            x += width + px(4);
        }
    }
    // ---- layout tag (after the pills) ----
    if segments.layout {
        let tag = layout_tag(snap.layout);
        let rect = RECT {
            left: x + px(2),
            top: rc.top,
            right: x + px(2) + measure_text(hdc, tag),
            bottom: rc.bottom,
        };
        // SAFETY: hdc valid and font is selected for the whole draw_bar call.
        unsafe { draw_centered_text(hdc, rect, tag, colors.foreground, DRAW_TEXT_FORMAT(0)) };
        x = rect.right + px(4);
    }
    let pill_zone_right = x;

    // ---- right side, laid out from the right edge inwards ----
    // Each zone collapses when it's off or has nothing to show, and the
    // ones further in move out to fill the space, so the clock keeps its
    // place at the edge. Order from the edge: clock, battery, network,
    // volume, CPU/memory, then the pause indicator.
    let mut right_items: Vec<(String, u32, Option<Segment>)> = Vec::new();
    if segments.clock {
        right_items.push((clock_text(), colors.foreground, None));
    }
    if segments.battery
        && let Some(b) = current_battery()
    {
        right_items.push((format_battery(b), colors.foreground, None));
    }
    if segments.network
        && let Some(n) = current_network_cached()
    {
        right_items.push((format_network(n), colors.foreground, None));
    }
    if segments.volume
        && let Some(v) = volume_text()
    {
        right_items.push((v, colors.foreground, Some(Segment::Volume)));
    }
    if segments.system
        && let Some(s) = system_text()
    {
        right_items.push((s, colors.foreground, Some(Segment::System)));
    }
    // The pause indicator is in the active-pill colour.
    if segments.pause_indicator
        && let Some(label) = snap.right_label.clone()
    {
        right_items.push((label, colors.active_bg, None));
    }
    let mut hits = Hits {
        pills: pill_hits,
        ..Hits::default()
    };
    let mut edge = rc.right - px(10);
    let mut right_zone_left = edge;
    for (text, color, segment) in &right_items {
        let rect = RECT {
            left: edge - measure_text(hdc, text),
            top: rc.top,
            right: edge,
            bottom: rc.bottom,
        };
        // SAFETY: hdc valid; font selected for the whole draw_bar call.
        unsafe { draw_centered_text(hdc, rect, text, *color, DRAW_TEXT_FORMAT(0)) };
        match segment {
            Some(Segment::Volume) => hits.volume = Some(rect),
            Some(Segment::System) => hits.system = Some(rect),
            None => {}
        }
        right_zone_left = rect.left;
        edge = rect.left - px(12);
    }

    // ---- focused window (centred between the pills and the right side) ----
    let safe_left = pill_zone_right + px(10);
    let safe_right = right_zone_left - px(10);
    if segments.focused_title && safe_right > safe_left && !snap.focused_title.is_empty() {
        // SAFETY: hdc valid; font selected for the whole draw_bar call.
        unsafe { draw_focused(hdc, rc, safe_left, safe_right, snap, colors, segments, dpi) };
    }

    // Restore the DC's original font selection. The cache owns the font
    // handle we selected in; do NOT DeleteObject it.
    unsafe { SelectObject(hdc, old_font) };

    hits
}

/// Draw the focused window's icon, title and state tags as one group,
/// centred on the bar but kept within `safe_left..safe_right`. A title
/// that doesn't fit is shortened with an ellipsis; when even that leaves
/// too little room, the icon and tags give theirs up.
///
/// # Safety
/// `hdc` must be valid with the bar's font selected.
#[allow(clippy::too_many_arguments)]
unsafe fn draw_focused(
    hdc: HDC,
    rc: RECT,
    safe_left: i32,
    safe_right: i32,
    snap: &BarSnapshot,
    colors: &BarColors,
    segments: BarSegments,
    dpi: u32,
) {
    let px = |v: i32| dwmend_platform::dpi::scale(v, dpi);
    let bar_h = rc.bottom - rc.top;
    let icon_size = (bar_h - px(12)).clamp(px(12), px(24));
    let tags = if segments.window_state {
        snap.focused_tags.as_str()
    } else {
        ""
    };
    let tags_w = if tags.is_empty() {
        0
    } else {
        measure_text(hdc, tags)
    };
    let safe_w = safe_right - safe_left;
    let mut icon_part = if segments.focused_icon && snap.focused_icon != 0 {
        icon_size + px(6)
    } else {
        0
    };
    let mut tags_part = if tags_w > 0 { px(10) + tags_w } else { 0 };
    if safe_w - icon_part - tags_part < px(40) {
        (icon_part, tags_part) = (0, 0);
    }
    let title_w = measure_text(hdc, &snap.focused_title).min(safe_w - icon_part - tags_part);
    let group_w = icon_part + title_w + tags_part;
    let centre = (rc.left + rc.right) / 2;
    let left = (centre - group_w / 2)
        .max(safe_left)
        .min(safe_right - group_w);

    if icon_part > 0 {
        // SAFETY: the icon is the app's; drawing a handle that has since
        // gone just fails.
        let _ = unsafe {
            DrawIconEx(
                hdc,
                left,
                rc.top + (bar_h - icon_size) / 2,
                HICON(snap.focused_icon as *mut _),
                icon_size,
                icon_size,
                0,
                None,
                DI_NORMAL,
            )
        };
    }
    let title_rect = RECT {
        left: left + icon_part,
        top: rc.top,
        right: left + icon_part + title_w,
        bottom: rc.bottom,
    };
    // SAFETY: as for this function.
    unsafe {
        draw_centered_text(
            hdc,
            title_rect,
            &snap.focused_title,
            colors.foreground,
            DT_END_ELLIPSIS,
        )
    };
    if tags_part > 0 {
        let tags_rect = RECT {
            left: title_rect.right + px(10),
            top: rc.top,
            right: title_rect.right + px(10) + tags_w,
            bottom: rc.bottom,
        };
        // SAFETY: as for this function.
        unsafe { draw_centered_text(hdc, tags_rect, tags, colors.dim_fg, DRAW_TEXT_FORMAT(0)) };
    }
}

/// Snapshot of the device's battery state from `GetSystemPowerStatus`.
#[derive(Debug, Clone, Copy)]
struct BatteryStatus {
    /// 0..=100, or 255 if unknown.
    percent: u8,
    /// True if `ACLineStatus == 1` (charger plugged in).
    on_ac: bool,
}

/// Read the current battery state, or `None` for devices without a battery
/// (BatteryFlag bit 7 — e.g. desktop / docked workstation) or if the call
/// itself fails (which is exceedingly rare on Windows 10+).
fn current_battery() -> Option<BatteryStatus> {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: status is a valid out-param; the call is safe from any context.
    if unsafe { GetSystemPowerStatus(&mut status) }.is_err() {
        return None;
    }
    // BatteryFlag bit 7 (0x80) => "no system battery".
    if status.BatteryFlag & 0x80 != 0 {
        return None;
    }
    Some(BatteryStatus {
        percent: status.BatteryLifePercent,
        on_ac: status.ACLineStatus == 1,
    })
}

/// Format a `BatteryStatus` as `"<glyph> <percent>%"`. Uses a lightning
/// bolt when on AC, otherwise a generic battery glyph; both are BMP code
/// points present in the default Segoe UI Symbol fallback chain on every
/// Windows 10 and 11 build.
fn format_battery(b: BatteryStatus) -> String {
    let glyph = if b.on_ac { '\u{26A1}' } else { '\u{1F50B}' };
    if b.percent == 255 {
        format!("{glyph} \u{2014}")
    } else {
        format!("{glyph} {}%", b.percent)
    }
}

/// Active network interface kind. `Ethernet` wins over `WiFi` when both are
/// up because Windows itself prefers Ethernet's lower metric route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NetworkKind {
    Ethernet,
    WiFi,
}

/// TTL for the `current_network` cache. `GetAdaptersAddresses` walks every
/// virtual + physical NIC on the box and allocates a multi-KB buffer; on a
/// Docker / Hyper-V / WSL2 host that's a non-trivial call. We were running
/// it on every `WM_PAINT` (~1 Hz from the clock alone). 5 s of staleness
/// is invisible for an indicator that only distinguishes ethernet vs wifi
/// vs offline.
const NETWORK_CACHE_TTL: Duration = Duration::from_secs(5);

/// Last network lookup result + its timestamp. `None` outer = not yet
/// queried; `None` inner = queried and found no active adapter.
static NETWORK_CACHE: Mutex<Option<(Instant, Option<NetworkKind>)>> = Mutex::new(None);

/// `current_network` wrapped with a 5-second TTL cache. Called from every
/// `draw_bar`; the cached value is returned for the vast majority of paints.
fn current_network_cached() -> Option<NetworkKind> {
    let now = Instant::now();
    {
        let guard = NETWORK_CACHE.lock();
        if let Some((at, val)) = guard.as_ref()
            && now.duration_since(*at) < NETWORK_CACHE_TTL
        {
            return *val;
        }
    }
    // Cache miss / stale: drop the lock before the slow call so a concurrent
    // paint on another thread can still serve a stale value. The bar thread
    // is currently single-threaded, but releasing the lock keeps this
    // robust if that ever changes.
    let fresh = current_network();
    *NETWORK_CACHE.lock() = Some((now, fresh));
    fresh
}

/// Walk `GetAdaptersAddresses` and return whichever active adapter type the
/// user is most likely "using". Ignores adapters that aren't `IfOperStatusUp`,
/// and any IfType other than Ethernet (6) or 802.11 WiFi (71) so that
/// loopback, tunnels, etc. don't trigger a misleading icon.
///
/// **Caveat:** virtual Ethernet adapters from Docker / Hyper-V / WSL2 / VPNs
/// also report `IF_TYPE_ETHERNET_CSMACD`, so a WiFi-only laptop running
/// Docker will show the Ethernet icon. Filtering those out reliably would
/// require `GetBestInterfaceEx`; deferred for v1.
///
/// **Why no WiFi SSID label?** Reading the SSID via `WlanQueryInterface`
/// triggers the OS-level "App is using your location" prompt because
/// Windows treats raw SSID access as a location signal (WiFi databases
/// can be reverse-geocoded). The non-location-gated alternative,
/// `INetworkListManager`, is not exposed by `windows-rs 0.58` (the version
/// pinned in this workspace), and bumping to 0.62+ requires a wider API
/// migration we deferred for v1. So the bar shows a glyph only and the
/// network name lives in the system tray's network flyout where the user
/// already expects it.
fn current_network() -> Option<NetworkKind> {
    const AF_UNSPEC: u32 = 0;
    const NO_ERROR: u32 = 0;
    const ERROR_BUFFER_OVERFLOW: u32 = 111;
    let flags = GET_ADAPTERS_ADDRESSES_FLAGS(
        GAA_FLAG_SKIP_ANYCAST.0
            | GAA_FLAG_SKIP_MULTICAST.0
            | GAA_FLAG_SKIP_DNS_SERVER.0
            | GAA_FLAG_SKIP_FRIENDLY_NAME.0,
    );

    // Pass 1: ask for the required buffer size.
    let mut size: u32 = 0;
    // SAFETY: passing None for both reserved and adapteraddresses is the
    // documented "size query" pattern; size is a valid out-param.
    let rc1 = unsafe { GetAdaptersAddresses(AF_UNSPEC, flags, None, None, &mut size) };
    if rc1 != ERROR_BUFFER_OVERFLOW || size == 0 {
        return None;
    }

    // Pass 2: fill the buffer.
    let mut buf = vec![0u8; size as usize];
    let head = buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: buffer is sized per pass 1; head is a valid out-pointer.
    let rc2 = unsafe { GetAdaptersAddresses(AF_UNSPEC, flags, None, Some(head), &mut size) };
    if rc2 != NO_ERROR {
        return None;
    }

    let mut found_ethernet = false;
    let mut found_wifi = false;
    let mut cursor: *const IP_ADAPTER_ADDRESSES_LH = head;
    while !cursor.is_null() {
        // SAFETY: the OS allocates a linked list inside our buffer; each
        // node is valid until we drop `buf`, which outlives this loop.
        let adapter = unsafe { &*cursor };
        if adapter.OperStatus == IfOperStatusUp {
            match adapter.IfType {
                IF_TYPE_ETHERNET_CSMACD => found_ethernet = true,
                IF_TYPE_IEEE80211 => found_wifi = true,
                _ => {}
            }
        }
        cursor = adapter.Next;
    }

    if found_ethernet {
        Some(NetworkKind::Ethernet)
    } else if found_wifi {
        Some(NetworkKind::WiFi)
    } else {
        None
    }
}

/// Glyph-only string for the network indicator. Uses BMP-friendly emoji
/// that render in the default Segoe UI Symbol fallback chain. See
/// [`current_network`] for why we deliberately don't include the SSID /
/// adapter name (location-permission prompt avoidance).
fn format_network(kind: NetworkKind) -> String {
    match kind {
        NetworkKind::Ethernet => "\u{1F310}".to_string(), // globe with meridians
        NetworkKind::WiFi => "\u{1F4F6}".to_string(),     // antenna bars
    }
}

/// Render `s` centred within `rect` on a single vertically-centred line,
/// using the currently-selected font. `color` is a Win32 COLORREF
/// (`0x00BBGGRR`). `extra_flags` is OR-ed onto the baseline
/// `DT_CENTER | DT_VCENTER | DT_SINGLELINE` — typically `0`, or
/// `DT_END_ELLIPSIS` for text that may need to be truncated.
///
/// Centralises three things every bar element used to do by hand:
///   1. Convert the `&str` to a NUL-less `Vec<u16>` (the trailing NUL
///      otherwise becomes an invisible glyph that throws off `DT_CENTER`).
///   2. Pick a text colour.
///   3. Hand a fresh mutable `RECT` to `DrawTextW` (the call mutates it).
unsafe fn draw_centered_text(
    hdc: HDC,
    rect: RECT,
    s: &str,
    color: u32,
    extra_flags: DRAW_TEXT_FORMAT,
) {
    // SAFETY: caller has selected a valid font into `hdc`.
    unsafe { SetTextColor(hdc, COLORREF(color)) };
    let mut wide = utf16_owned(s);
    let mut text_rc = rect;
    // SAFETY: hdc valid; wide and text_rc are valid out-params.
    unsafe {
        DrawTextW(
            hdc,
            &mut wide,
            &mut text_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | extra_flags,
        );
    }
}

/// `[bar] time_format` and `date_format`, set by [`set_clock_format`].
static CLOCK_FORMAT: Mutex<(String, String)> = Mutex::new((String::new(), String::new()));

/// Set how the clock shows the time and date: `"short"` or `"long"` for
/// the user's Windows formats, a Windows format picture (`"HH:mm:ss"`,
/// `"ddd d MMM"`), or for the date an empty string to leave it out.
pub fn set_clock_format(time: &str, date: &str) {
    *CLOCK_FORMAT.lock() = (time.trim().to_string(), date.trim().to_string());
    invalidate_all_bars();
}

/// The clock's text: the date (if shown) then the time, in the formats
/// from [`set_clock_format`]. Read each time, so a change of the Windows
/// formats shows on the next tick.
fn clock_text() -> String {
    // SAFETY: GetLocalTime takes no inputs and always succeeds.
    let now = unsafe { GetLocalTime() };
    let (time_format, date_format) = CLOCK_FORMAT.lock().clone();
    let time = format_time(&now, &time_format);
    match format_date(&now, &date_format) {
        Some(date) => format!("{date}  {time}"),
        None => time,
    }
}

/// `now`'s date in `format` (see [`set_clock_format`]); `None` for an
/// empty format or if it can't be formatted.
fn format_date(now: &SYSTEMTIME, format: &str) -> Option<String> {
    let (flags, picture) = match format {
        "" => return None,
        "short" => (DATE_SHORTDATE, None),
        "long" => (DATE_LONGDATE, None),
        picture => (ENUM_DATE_FORMATS_FLAGS(0), Some(wide_z(picture))),
    };
    let picture = picture
        .as_ref()
        .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
    let mut out = [0u16; 80];
    // SAFETY: `now` outlives the call; `picture` is null or NUL-terminated;
    // the output buffer is a valid slice.
    let len = unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            flags,
            Some(now),
            picture,
            Some(&mut out),
            PCWSTR::null(),
        )
    };
    // `len` counts the terminating NUL.
    (len > 1).then(|| String::from_utf16_lossy(&out[..len as usize - 1]))
}

/// `now`'s time in `format` (see [`set_clock_format`]): `"short"` (or
/// empty) is the taskbar's short time format, e.g. `9:41 PM` or `21:41`.
fn format_time(now: &SYSTEMTIME, format: &str) -> String {
    let mut short = [0u16; 80];
    let picture;
    let (format, flags) = match format {
        "long" => (PCWSTR::null(), TIME_FORMAT_FLAGS(0)),
        "" | "short" => {
            // SAFETY: a null locale name means the user's default locale;
            // the buffer is a valid slice for the call.
            let len =
                unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SSHORTTIME, Some(&mut short)) };
            // Without the short format, fall back to the locale's long one
            // minus the seconds.
            if len > 0 {
                (PCWSTR(short.as_ptr()), TIME_FORMAT_FLAGS(0))
            } else {
                (PCWSTR::null(), TIME_NOSECONDS)
            }
        }
        custom => {
            picture = wide_z(custom);
            (PCWSTR(picture.as_ptr()), TIME_FORMAT_FLAGS(0))
        }
    };
    let mut out = [0u16; 80];
    // SAFETY: `now` outlives the call, `format` is null or NUL-terminated,
    // and the output buffer is a valid slice.
    let len = unsafe { GetTimeFormatEx(PCWSTR::null(), flags, Some(now), format, Some(&mut out)) };
    if len > 1 {
        // `len` counts the terminating NUL.
        return String::from_utf16_lossy(&out[..len as usize - 1]);
    }
    format!("{}:{:02}", now.wHour, now.wMinute)
}

/// `s` as a NUL-terminated wide string.
fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn measure_text(hdc: HDC, s: &str) -> i32 {
    let mut wide = utf16_owned(s);
    let mut rc = RECT::default();
    // DT_CALCRECT mutates rc to the bounding box but does not draw.
    // SAFETY: hdc valid; rc and wide are valid.
    unsafe {
        DrawTextW(
            hdc,
            &mut wide,
            &mut rc,
            windows::Win32::Graphics::Gdi::DT_CALCRECT
                | windows::Win32::Graphics::Gdi::DT_SINGLELINE,
        );
    }
    rc.right - rc.left
}

// ---- helpers ---------------------------------------------------------------

#[inline]
fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn utf16(bytes: &[u8]) -> Vec<u16> {
    bytes.iter().map(|&b| b as u16).collect()
}

/// Convert a `&str` into a `Vec<u16>` for `DrawTextW`. **No trailing NUL**:
/// `DrawTextW`'s third argument is the buffer length, so a NUL would be
/// counted as an extra (invisible) character and `DT_CENTER` would shift
/// the visible glyphs left to make room for it — producing the classic
/// "highlight not centred on the number" look.
fn utf16_owned(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_notches_add_up_and_turn_into_steps() {
        // One mouse notch down is one step to the next workspace.
        assert_eq!(wheel_steps(0, -120), (0, -1));
        assert_eq!(wheel_steps(0, 240), (0, 2));
        // A touchpad's small deltas carry over until they make a notch.
        let (rest, steps) = wheel_steps(0, 50);
        assert_eq!((rest, steps), (50, 0));
        assert_eq!(wheel_steps(rest, 80), (10, 1));
        // Turning back eats into what's carried.
        assert_eq!(wheel_steps(50, -80), (-30, 0));
    }

    #[test]
    fn named_pills_show_the_number_then_the_name() {
        let ws = |name: Option<&str>| WorkspaceState {
            id: 3,
            name: name.map(str::to_string),
            is_active: false,
            is_visible: false,
            has_windows: false,
            attention: false,
        };
        assert_eq!(pill_label(&ws(None)), "3");
        assert_eq!(pill_label(&ws(Some("chat"))), "3 chat");
    }

    #[test]
    fn clock_formats_take_windows_pictures() {
        let now = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDayOfWeek: 3,
            wDay: 9,
            wHour: 19,
            wMinute: 5,
            wSecond: 7,
            wMilliseconds: 0,
        };
        assert_eq!(
            format_date(&now, "yyyy-MM-dd").as_deref(),
            Some("2026-12-09")
        );
        assert_eq!(format_date(&now, ""), None, "no date");
        assert_eq!(format_time(&now, "HH:mm:ss"), "19:05:07");
    }
}
