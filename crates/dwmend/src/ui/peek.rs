//! Window peek — sticky-mode window picker overlay.
//!
//! ## What it is
//!
//! Pressing the configured `peek_toggle` combo opens a centred
//! overlay on the focused monitor that displays a grid of live DWM
//! thumbnails — one cell per managed window on the focused
//! workspace, or with `peek_toggle all`, on every workspace, grouped
//! into labelled rows per workspace. Cells wrap onto as many rows as
//! fit in 80 % of the monitor's height, shrinking below `cell_min_w`
//! only when they must.
//!
//! While it's open, Esc, Enter, the arrow keys and Tab / Shift+Tab are
//! registered as hotkeys (see [`crate::hotkey::peek_keys`]),
//! so they reach peek rather than the app underneath, and are released
//! when it closes. The focus direction bindings (`Alt+H/J/K/L` by
//! default) also move the highlight. A click on a cell picks that
//! window. `peek_confirm` or Enter commits the selection; Esc,
//! `peek_toggle` or any other command dismisses it. The overlay never
//! takes focus.
//!
//! ## Why DWM thumbnails (instead of GDI snapshots)
//!
//! `DwmRegisterThumbnail` returns a handle that DWM keeps alive at
//! compositor rate — the thumbnail is a *live* mirror of the source
//! window's output, updated for free as the user navigates. GDI
//! `BitBlt` snapshots would be stale by the time the user picks a
//! cell, and require a per-frame refresh loop.
//!
//! A window that is hidden (`SW_HIDE`, which is how DWMend hides other
//! workspaces) has no live image: depending on timing DWM reports a 0×0
//! source, refuses to register it, or substitutes a generic light
//! 200×108 placeholder. So hidden windows, and any window DWM can't
//! give a thumbnail of, are drawn as a card in the overlay's colours
//! with the window's icon. Minimised windows usually keep their last
//! frame, so they get a thumbnail when DWM has one.
//!
//! ## Architecture
//!
//! Mirrors [`bar`](super::bar) and [`toast`](super::toast):
//!
//! * One dedicated `dwmend-peek` thread owns a single hidden overlay
//!   HWND created at [`start`]. Show/hide cycles avoid CreateWindow
//!   latency on every peek session.
//! * Cells are bound to source HWNDs via `DwmRegisterThumbnail` /
//!   `DwmUpdateThumbnailProperties`. The overlay's WM_PAINT handler
//!   only fills the background and draws the highlight ring +
//!   titles; DWM composes the thumbnails on top.
//! * State (`PeekSession`) lives behind a `Mutex` so the daemon's
//!   command dispatch can mutate it from any thread.
//!
//! ## Sticky mode only (for v1)
//!
//! Tab-cycle mode (Alt-Tab style: hold modifier, tap key, release
//! to confirm) requires modifier-release detection, which the
//! current keyboard subsystem doesn't expose (it only sees
//! `WM_HOTKEY`).

use color_eyre::Result;
use color_eyre::eyre::eyre;
use crossbeam_channel::{Sender, bounded};
use dwmend_platform::{Direction, Rect as PRect};
use parking_lot::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FONT_CLIP_PRECISION,
    FONT_OUTPUT_PRECISION, FW_NORMAL, FillRect, GetStockObject, HBRUSH, HDC, HGDIOBJ,
    InvalidateRect, NULL_BRUSH, PAINTSTRUCT, PROOF_QUALITY, PS_SOLID, Rectangle, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyWindow, DispatchMessageW, DrawIconEx,
    GetMessageW, HICON, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MA_NOACTIVATE, MSG,
    PostThreadMessageW, RegisterClassExW, SET_WINDOW_POS_FLAGS, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SetWindowPos, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE,
    WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_PAINT, WM_QUIT, WM_USER,
    WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::commands::Command;
use crate::ids::WindowId;

// ---- public types ----------------------------------------------------------

/// User-tunable peek settings. Captured at startup; live updates
/// flow through [`set_config`].
#[derive(Debug, Clone, Copy)]
pub struct PeekConfig {
    /// Master switch. False makes [`open`] / [`cycle`] / [`confirm`]
    /// no-ops; the listener thread stays alive so re-enabling via
    /// reload takes effect immediately.
    pub enabled: bool,
    /// Pixel ratio of the overlay relative to the focused monitor's
    /// work area width. 0.8 = 80% wide.
    pub width_ratio: f32,
    /// Cell aspect ratio (width / height). 1.6 ≈ 16:10 windows;
    /// 1.78 = 16:9.
    pub cell_aspect: f32,
    /// Min / max cell widths in pixels. The overlay picks the widest
    /// cell, up to `cell_max_w`, at which every cell fits in 80 % of
    /// the monitor's height, wrapping onto more rows; it goes below
    /// `cell_min_w` (down to half of it) only when it must.
    pub cell_min_w: i32,
    pub cell_max_w: i32,
    /// Show window titles below each thumbnail.
    pub show_titles: bool,
    /// Background fill of the overlay (`#RRGGBB` parsed by the
    /// host into a `COLORREF`).
    pub background: u32,
    /// Default text colour for titles / footer.
    pub foreground: u32,
    /// Highlight ring colour around the selected cell.
    pub highlight: u32,
}

impl Default for PeekConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            width_ratio: 0.8,
            cell_aspect: 1.6,
            cell_min_w: 140,
            cell_max_w: 280,
            show_titles: true,
            background: rgb(0x1E, 0x1E, 0x2E),
            foreground: rgb(0xC0, 0xC0, 0xC0),
            highlight: rgb(0x4F, 0xC3, 0xF7),
        }
    }
}

/// One window the picker can highlight. Built by the host crate's
/// `peek_toggle` from the workspaces' windows.
#[derive(Debug, Clone)]
pub struct PeekSource {
    pub window_id: WindowId,
    pub source_hwnd: isize,
    pub title: String,
}

/// A run of cells starting on a new row, under an optional label (the
/// workspace, in the all-workspaces view).
#[derive(Debug, Clone)]
pub struct PeekGroup {
    pub label: Option<String>,
    pub sources: Vec<PeekSource>,
}

/// Geometric placement spec passed in on every [`open`] call.
/// `monitor_bounds` is the full monitor rect (NOT the work area —
/// peek floats over the top of the bar/taskbar to maximise canvas).
#[derive(Debug, Clone, Copy)]
pub struct PeekMonitor {
    pub bounds: PRect,
    /// The monitor's DPI; the overlay is sized for it.
    pub dpi: u32,
}

// ---- shared state ----------------------------------------------------------

// Sizes at 100 % scaling, scaled for the monitor peek opens on.
const HIGHLIGHT_THICKNESS: i32 = 3;
const CELL_GAP: i32 = 12;
const TITLE_BAND_H: i32 = 22;
const FOOTER_BAND_H: i32 = 18;
/// Height of a workspace label above its group of cells.
const LABEL_BAND_H: i32 = 22;
const OUTER_PAD: i32 = 16;
/// Narrowest overlay, so the footer hint fits.
const MIN_OVERLAY_W: i32 = 360;
/// Largest icon drawn on a card.
const CARD_ICON: i32 = 48;
const OVERLAY_RADIUS: i32 = 12;
/// Space between a cell and its title, and below the footer.
const BAND_SPACING: i32 = 4;
const FONT_PX: i32 = 14;
/// Share of the monitor's height the overlay may take.
const MAX_HEIGHT_RATIO: f32 = 0.8;

/// Custom thread message: open or update the peek session. The host
/// pushes the new [`Session`] descriptor into [`PENDING`] and posts
/// this message; the listener thread builds the overlay against it.
const WM_PEEK_OPEN: u32 = WM_USER + 1;
/// Repaint without touching session data. Used by [`cycle`].
const WM_PEEK_REPAINT: u32 = WM_USER + 2;
/// Hide the overlay and unregister thumbnails.
const WM_PEEK_DISMISS: u32 = WM_USER + 3;

static LISTENER_TID: AtomicIsize = AtomicIsize::new(0);
static OPEN: AtomicBool = AtomicBool::new(false);
static OVERLAY: OnceLock<isize> = OnceLock::new();
static CONFIG: OnceLock<Mutex<PeekConfig>> = OnceLock::new();

/// Active session, or `None` when the overlay is hidden. Public
/// callers hold `is_open()` etc. behind this; the listener thread
/// reads it on WM_PAINT.
static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// Pending open request handed from caller to listener thread.
/// Replaces any prior pending request on coalescing.
static PENDING: Mutex<Option<PendingOpen>> = Mutex::new(None);

/// Cached fonts for title rendering, one per DPI in use. Created lazily
/// on paint and freed when the thread exits.
static FONTS: Mutex<Vec<(u32, isize)>> = Mutex::new(Vec::new());

/// Where a click on a cell sends `PeekConfirm`.
static COMMAND_TX: Mutex<Option<Sender<Command>>> = Mutex::new(None);

#[derive(Debug, Clone)]
struct PendingOpen {
    monitor: PeekMonitor,
    groups: Vec<PeekGroup>,
    initial_focused: Option<WindowId>,
}

#[derive(Debug)]
struct Session {
    /// Per-cell state, in reading order (left to right, then down).
    cells: Vec<Cell>,
    /// Group labels and where to draw them, with the range of
    /// `cells` each one heads.
    labels: Vec<Label>,
    /// 0..cells.len(); valid as long as cells is non-empty.
    highlight_idx: usize,
    /// DPI of the monitor the overlay is on.
    dpi: u32,
}

#[derive(Debug)]
struct Label {
    text: String,
    rect: RECT,
    cells: std::ops::Range<usize>,
}

#[derive(Debug)]
struct Cell {
    window_id: WindowId,
    title: String,
    /// Position relative to the overlay's client area.
    rect: RECT,
    /// HTHUMBNAIL stored as `isize` so the struct is `Send`.
    /// `0` when DWM has nothing to show (the window is hidden or
    /// minimised) or registration failed: the cell is drawn as a
    /// card with `icon` instead.
    thumb: isize,
    /// The window's `HICON` for its card, or `0`.
    icon: isize,
}

// ---- public API ------------------------------------------------------------

/// Spawn the peek listener thread + pre-create the overlay HWND
/// (hidden). Must be called once after the daemon has its config.
/// Subsequent calls return an error so an accidental double-start
/// doesn't leak threads.
pub fn start(cfg: PeekConfig) -> Result<()> {
    if LISTENER_TID.load(Ordering::SeqCst) != 0 {
        return Err(eyre!("peek::start called more than once"));
    }
    let _ = CONFIG.set(Mutex::new(cfg));

    let (init_tx, init_rx) = bounded::<std::result::Result<isize, String>>(1);
    std::thread::Builder::new()
        .name("dwmend-peek".into())
        .spawn(move || run_peek_thread(init_tx))
        .map_err(|e| eyre!("spawn dwmend-peek thread: {e}"))?;

    match init_rx
        .recv()
        .map_err(|_| eyre!("peek thread died during init"))?
    {
        Ok(hwnd_isize) => {
            let _ = OVERLAY.set(hwnd_isize);
            tracing::info!("peek subsystem initialised");
            Ok(())
        }
        Err(e) => Err(eyre!("peek init failed: {e}")),
    }
}

/// Replace the live config. Subsequent open sessions use the new
/// values; an in-progress session keeps the values it was opened
/// with so colours don't change mid-pick.
pub fn set_config(new_cfg: PeekConfig) {
    if let Some(slot) = CONFIG.get() {
        *slot.lock() = new_cfg;
    }
}

/// True from [`open`] until [`dismiss`] or [`confirm`], even before the
/// peek thread has drawn the overlay. The keys peek takes and the hidden
/// focus border go with it, so they can't outlast it. Cheap; used by the
/// command dispatcher to route focus_direction into peek navigation.
pub fn is_open() -> bool {
    OPEN.load(Ordering::SeqCst)
}

/// Open the overlay on `monitor` with `groups`. No-op when the
/// subsystem is disabled, hasn't started, or there are no sources.
/// `initial_focused` controls which cell is highlighted first;
/// callers typically pass the WM's currently focused window.
pub fn open(monitor: PeekMonitor, groups: Vec<PeekGroup>, initial_focused: Option<WindowId>) {
    if !config_snapshot().enabled {
        return;
    }
    let groups: Vec<PeekGroup> = groups
        .into_iter()
        .filter(|g| !g.sources.is_empty())
        .collect();
    if groups.is_empty() {
        return;
    }
    let tid = LISTENER_TID.load(Ordering::SeqCst) as u32;
    if tid == 0 {
        return;
    }
    *PENDING.lock() = Some(PendingOpen {
        monitor,
        groups,
        initial_focused,
    });
    OPEN.store(true, Ordering::SeqCst);
    grab_keys(true);
    // Both are top-most; the border could end up above the overlay.
    dwmend_platform::focus_border::set_suppressed(true);
    // SAFETY: PostThreadMessageW with a non-zero TID is documented safe.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_PEEK_OPEN, WPARAM(0), LPARAM(0));
    }
}

/// Where a click on a cell sends `PeekConfirm`. Set once by the daemon.
pub fn set_command_tx(tx: Sender<Command>) {
    *COMMAND_TX.lock() = Some(tx);
}

/// Take Esc, Enter, the arrows and Tab from the app underneath while
/// the overlay is open, or give them back.
fn grab_keys(on: bool) {
    let keys = if on {
        crate::hotkey::peek_keys()
    } else {
        Vec::new()
    };
    dwmend_platform::keyboard::set_extra(keys);
}

/// Move the highlight by `delta` (negative = backward, positive =
/// forward) in reading order. Wraps at both ends. No-op when peek
/// isn't open.
pub fn cycle(delta: i32) {
    update_highlight(|cells, cur| {
        let len = cells.len() as i32;
        ((cur as i32 + delta).rem_euclid(len)) as usize
    });
}

/// Move the highlight one cell in `dir` on the grid (see [`step`]).
/// No-op when peek isn't open.
pub fn navigate(dir: Direction) {
    update_highlight(|cells, cur| {
        let rects: Vec<RECT> = cells.iter().map(|c| c.rect).collect();
        step(&rects, cur, dir)
    });
}

fn update_highlight(next: impl FnOnce(&[Cell], usize) -> usize) {
    let mut moved = false;
    {
        let mut guard = SESSION.lock();
        if let Some(s) = guard.as_mut()
            && !s.cells.is_empty()
        {
            let new = next(&s.cells, s.highlight_idx);
            if new != s.highlight_idx {
                s.highlight_idx = new;
                moved = true;
            }
        }
    }
    if moved {
        post_repaint();
    }
}

/// The cell `dir` of `cur` among `rects` (cells in reading order).
/// Left and right step through the list, wrapping round. Up and down go
/// to the nearest cell, by centre, on the row above or below, wrapping
/// from the last row to the first; with a single row they act like left
/// and right, so `$mod+J/K` still cycle.
fn step(rects: &[RECT], cur: usize, dir: Direction) -> usize {
    let n = rects.len();
    if n == 0 {
        return 0;
    }
    let mut rows: Vec<i32> = rects.iter().map(|r| r.top).collect();
    rows.sort_unstable();
    rows.dedup();
    let (prev, next) = ((cur + n - 1) % n, (cur + 1) % n);
    let up = match dir {
        Direction::Left => return prev,
        Direction::Right => return next,
        Direction::Up if rows.len() < 2 => return prev,
        Direction::Down if rows.len() < 2 => return next,
        Direction::Up => true,
        Direction::Down => false,
    };
    let row = rows.iter().position(|&t| t == rects[cur].top).unwrap_or(0);
    let target = if up {
        (row + rows.len() - 1) % rows.len()
    } else {
        (row + 1) % rows.len()
    };
    let centre = |r: &RECT| (r.left + r.right) / 2;
    let x = centre(&rects[cur]);
    (0..n)
        .filter(|&i| rects[i].top == rows[target])
        .min_by_key(|&i| (centre(&rects[i]) - x).abs())
        .unwrap_or(cur)
}

/// Close the overlay without committing. Returns the highlighted
/// `WindowId` so callers that want "dismiss-but-track-selection"
/// can do so (currently unused).
pub fn dismiss() -> Option<WindowId> {
    let last_pick = SESSION
        .lock()
        .as_ref()
        .and_then(|s| s.cells.get(s.highlight_idx).map(|c| c.window_id));
    close();
    dwmend_platform::focus_border::set_suppressed(false);
    last_pick
}

/// Commit the current selection. Returns the `WindowId` the caller
/// should focus, or `None` when peek wasn't open or had nothing
/// highlighted yet (it's closed either way). With a pick, the focus
/// border stays hidden; the caller shows it again
/// (`focus_border::set_suppressed(false)`) once the pick has focus, so
/// it doesn't flash round the old window first.
pub fn confirm() -> Option<WindowId> {
    if !OPEN.load(Ordering::SeqCst) {
        return None;
    }
    let pick = SESSION
        .lock()
        .as_ref()
        .and_then(|s| s.cells.get(s.highlight_idx).map(|c| c.window_id));
    close();
    if pick.is_none() {
        dwmend_platform::focus_border::set_suppressed(false);
    }
    pick
}

/// Mark peek closed, give the keys back and hide the overlay.
fn close() {
    OPEN.store(false, Ordering::SeqCst);
    grab_keys(false);
    let tid = LISTENER_TID.load(Ordering::SeqCst) as u32;
    if tid != 0 {
        // SAFETY: PostThreadMessageW with a valid TID.
        unsafe {
            let _ = PostThreadMessageW(tid, WM_PEEK_DISMISS, WPARAM(0), LPARAM(0));
        }
    }
}

/// Cooperative shutdown.
pub fn stop() {
    let tid = LISTENER_TID.load(Ordering::SeqCst) as u32;
    if tid == 0 {
        return;
    }
    // SAFETY: PostThreadMessageW with a valid TID.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
    }
}

// ---- helpers ---------------------------------------------------------------

fn config_snapshot() -> PeekConfig {
    CONFIG.get().map(|m| *m.lock()).unwrap_or_default()
}

fn post_repaint() {
    let tid = LISTENER_TID.load(Ordering::SeqCst) as u32;
    if tid == 0 {
        return;
    }
    // SAFETY: PostThreadMessageW with a valid TID.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_PEEK_REPAINT, WPARAM(0), LPARAM(0));
    }
}

#[inline]
fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

/// `a` moved a fraction `t` of the way towards `b`, per channel.
fn blend(a: u32, b: u32, t: f32) -> u32 {
    let ch = |shift: u32| {
        let (x, y) = (((a >> shift) & 0xFF) as f32, ((b >> shift) & 0xFF) as f32);
        ((x + (y - x) * t).round() as u32) << shift
    };
    ch(0) | ch(8) | ch(16)
}

fn utf16(bytes: &[u8]) -> Vec<u16> {
    bytes.iter().map(|&b| b as u16).collect()
}

// ---- listener thread -------------------------------------------------------

fn run_peek_thread(init_tx: Sender<std::result::Result<isize, String>>) {
    // SAFETY: GetCurrentThreadId is always safe.
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() } as isize;

    let class_name = utf16(b"DwmendPeekOverlay\0");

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
        // SAFETY: shared system arrow cursor; never freed by us.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        ..Default::default()
    };
    // SAFETY: class fully initialised; class_name null-terminated.
    let class_atom = unsafe { RegisterClassExW(&class) };
    if class_atom == 0 {
        let _ = init_tx.send(Err("RegisterClassExW failed".into()));
        return;
    }

    // Pre-create the overlay HWND hidden. Position is overwritten on
    // each `open()` call. Must be a top-level window (not message-only)
    // for DwmRegisterThumbnail to work.
    let ex = WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0);
    // SAFETY: parameters are valid; PCWSTR pointers outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            ex,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(class_name.as_ptr()),
            WS_POPUP,
            0,
            0,
            16,
            16, // placeholder; overwritten on open
            None,
            None,
            Some(hinst),
            None,
        )
    };
    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => {
            let _ = init_tx.send(Err(format!("CreateWindowExW: {e}")));
            return;
        }
    };

    // Published only once the overlay exists, so a failed start leaves
    // peek disabled (`open` checks for a thread) rather than half-working.
    LISTENER_TID.store(tid, Ordering::SeqCst);
    let _ = init_tx.send(Ok(hwnd.0 as isize));
    tracing::info!(tid, "peek thread started");

    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out-param; hwnd=None pumps both
        // overlay messages and our thread messages.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break; // WM_QUIT (0) or error (-1)
        }
        // Thread messages (msg.hwnd null) DispatchMessageW skips,
        // so we handle them inline.
        if msg.hwnd.0.is_null() {
            match msg.message {
                WM_PEEK_OPEN => handle_open(hwnd),
                WM_PEEK_REPAINT => {
                    // SAFETY: hwnd from our own CreateWindow.
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                WM_PEEK_DISMISS => handle_dismiss(hwnd),
                _ => {}
            }
            continue;
        }
        // SAFETY: msg is populated.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Cleanup on quit.
    handle_dismiss(hwnd);
    // SAFETY: hwnd from our own CreateWindow.
    let _ = unsafe { DestroyWindow(hwnd) };
    let f = std::mem::take(&mut *FONTS.lock());
    for (_, font) in f {
        // SAFETY: font handle from CreateFontW; not double-freed.
        let _ = unsafe { DeleteObject(HGDIOBJ(font as *mut _)) };
    }
    LISTENER_TID.store(0, Ordering::SeqCst);
    tracing::info!("peek thread exited");
}

/// Sizes for [`layout_grid`], in physical px.
#[derive(Debug, Clone, Copy)]
struct GridSpec {
    /// The widest and tallest the grid may be.
    max_w: i32,
    max_h: i32,
    gap: i32,
    cell_min_w: i32,
    cell_max_w: i32,
    /// Cell width / height.
    aspect: f32,
    /// Space below each cell for its title, or 0.
    title_h: i32,
    /// Space above each group for its label, or 0.
    label_h: i32,
}

#[derive(Debug, PartialEq)]
struct Grid {
    w: i32,
    h: i32,
    /// Each cell's thumbnail rect, in reading order, from (0, 0).
    cells: Vec<RECT>,
    /// Each group's label band.
    labels: Vec<RECT>,
}

/// Lay out `groups` (each a count of cells, at least 1) as rows of
/// equal cells, each group starting a new row under its label. Picks
/// the widest cell, up to `cell_max_w`, at which everything fits in
/// `max_h`; below `cell_min_w` only if it must, down to half of it.
fn layout_grid(groups: &[usize], spec: GridSpec) -> Grid {
    let floor = (spec.cell_min_w.min(spec.cell_max_w) / 2).max(16);
    let cell_h = |w: i32| (w as f32 / spec.aspect.max(0.5)).round() as i32;
    let cols = |w: i32| ((spec.max_w + spec.gap) / (w + spec.gap)).max(1) as usize;
    let rows_of = |n: usize, cols: usize| n.div_ceil(cols) as i32;
    let height = |w: i32| {
        let rows: i32 = groups.iter().map(|&n| rows_of(n, cols(w))).sum();
        rows * (cell_h(w) + spec.title_h)
            + (rows - 1).max(0) * spec.gap
            + groups.len() as i32 * spec.label_h
    };
    let w = (floor..=spec.cell_max_w.max(floor))
        .rev()
        .find(|&w| height(w) <= spec.max_h)
        .unwrap_or(floor);
    let (h, cols) = (cell_h(w), cols(w));

    let used_cols = groups.iter().map(|&n| n.min(cols)).max().unwrap_or(1) as i32;
    let grid_w = used_cols * w + (used_cols - 1).max(0) * spec.gap;
    let row_pitch = h + spec.title_h + spec.gap;
    let mut grid = Grid {
        w: grid_w,
        h: 0,
        cells: Vec::new(),
        labels: Vec::new(),
    };
    let mut y = 0;
    for (g, &n) in groups.iter().enumerate() {
        if g > 0 {
            y += spec.gap;
        }
        grid.labels.push(RECT {
            left: 0,
            top: y,
            right: grid_w,
            bottom: y + spec.label_h,
        });
        y += spec.label_h;
        for i in 0..n {
            let (row, col) = ((i / cols) as i32, (i % cols) as i32);
            let (x, top) = (col * (w + spec.gap), y + row * row_pitch);
            grid.cells.push(RECT {
                left: x,
                top,
                right: x + w,
                bottom: top + h,
            });
        }
        y += rows_of(n, cols) * row_pitch - spec.gap;
    }
    grid.h = y;
    grid
}

/// Handle WM_PEEK_OPEN: tear down any prior session, lay out cells,
/// register DWM thumbnails, position + show the overlay. Always shows
/// the latest request, which stays in `PENDING`, and only while peek is
/// still open: messages can queue up as open, dismiss, open while a
/// slow build runs, and each must leave the overlay matching
/// [`is_open`].
fn handle_open(hwnd: HWND) {
    // First dispose of any prior session.
    handle_dismiss(hwnd);
    if !OPEN.load(Ordering::SeqCst) {
        return;
    }
    let pending = match PENDING.lock().clone() {
        Some(p) => p,
        None => return,
    };
    let cfg = config_snapshot();
    let bounds = pending.monitor.bounds;
    let dpi = pending.monitor.dpi;
    let px = |v: i32| dwmend_platform::dpi::scale(v, dpi);
    let pad = px(OUTER_PAD);
    let footer_h = px(FOOTER_BAND_H);

    let max_overlay_w = ((bounds.w as f32) * cfg.width_ratio.clamp(0.3, 1.0)).round() as i32;
    let labelled = pending.groups.iter().any(|g| g.label.is_some());
    let spec = GridSpec {
        max_w: max_overlay_w - 2 * pad,
        max_h: ((bounds.h as f32) * MAX_HEIGHT_RATIO).round() as i32 - 2 * pad - footer_h,
        gap: px(CELL_GAP),
        cell_min_w: px(cfg.cell_min_w),
        cell_max_w: px(cfg.cell_max_w),
        aspect: cfg.cell_aspect,
        title_h: if cfg.show_titles {
            px(BAND_SPACING) + px(TITLE_BAND_H)
        } else {
            0
        },
        label_h: if labelled { px(LABEL_BAND_H) } else { 0 },
    };
    let counts: Vec<usize> = pending.groups.iter().map(|g| g.sources.len()).collect();
    let grid = layout_grid(&counts, spec);

    // Hug the grid, centred on the monitor.
    let overlay_w = (grid.w + 2 * pad).max(px(MIN_OVERLAY_W));
    let overlay_h = pad + grid.h + footer_h + pad;
    let overlay_x = bounds.x + (bounds.w - overlay_w) / 2;
    let overlay_y = bounds.y + (bounds.h - overlay_h) / 2;
    let (dx, dy) = ((overlay_w - grid.w) / 2, pad);
    let shift = |r: &RECT| RECT {
        left: r.left + dx,
        top: r.top + dy,
        right: r.right + dx,
        bottom: r.bottom + dy,
    };

    let mut cells: Vec<Cell> = Vec::with_capacity(grid.cells.len());
    let mut labels: Vec<Label> = Vec::new();
    let mut rects = grid.cells.iter();
    for (group, label_rect) in pending.groups.iter().zip(&grid.labels) {
        let first = cells.len();
        for src in &group.sources {
            let rect = shift(rects.next().expect("a rect per source"));
            // A hidden window (on another workspace) gets a card: DWM has
            // either nothing for it or a generic light placeholder.
            let window = dwmend_platform::window::Window(src.source_hwnd);
            let thumb = if window.is_visible() {
                register_thumb(hwnd, src.source_hwnd, rect)
            } else {
                0
            };
            let icon = if thumb == 0 {
                window.icon().unwrap_or(0)
            } else {
                0
            };
            cells.push(Cell {
                window_id: src.window_id,
                title: src.title.clone(),
                rect,
                thumb,
                icon,
            });
        }
        if let Some(text) = &group.label {
            labels.push(Label {
                text: text.clone(),
                rect: shift(label_rect),
                cells: first..cells.len(),
            });
        }
    }

    // Initial highlight: prefer the caller-provided window; else 0.
    let highlight_idx = pending
        .initial_focused
        .and_then(|w| cells.iter().position(|c| c.window_id == w))
        .unwrap_or(0);

    *SESSION.lock() = Some(Session {
        cells,
        labels,
        highlight_idx,
        dpi,
    });

    // Position + show.
    // SAFETY: hwnd from our own CreateWindow; HWND_TOPMOST keeps us
    // above app windows; SWP_NOACTIVATE preserves focus.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            overlay_x,
            overlay_y,
            overlay_w,
            overlay_h,
            SET_WINDOW_POS_FLAGS(SWP_NOACTIVATE.0),
        )
    };
    // SAFETY: hwnd from our own CreateWindow.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    // SAFETY: hwnd from our own CreateWindow.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Handle WM_PEEK_DISMISS: unregister thumbnails, clear session,
/// hide overlay. Idempotent.
fn handle_dismiss(hwnd: HWND) {
    let session = SESSION.lock().take();
    if let Some(s) = session {
        for c in &s.cells {
            unregister_thumb(c.thumb);
        }
    }
    // SAFETY: hwnd from our own CreateWindow.
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
}

/// Register a single DWM thumbnail. Returns the handle, or `0` when
/// DWM has nothing to show for the window (a 0×0 source, e.g. a
/// minimised window without a saved frame) or registration failed;
/// the cell is then drawn as an icon card, and can still be picked.
fn register_thumb(dest: HWND, source: isize, dest_rect: RECT) -> isize {
    let src_hwnd = HWND(source as *mut _);
    // SAFETY: dest is our own HWND; src is a user-window HWND
    // collected by the caller (already validated via WindowManager).
    // windows-rs 0.62 returns the new handle as a plain `isize`.
    let thumb = match unsafe { DwmRegisterThumbnail(dest, src_hwnd) } {
        Ok(t) => t,
        Err(_) => return 0,
    };
    // SAFETY: thumb just registered above.
    match unsafe { DwmQueryThumbnailSourceSize(thumb) } {
        Ok(size) if size.cx > 0 && size.cy > 0 => {}
        _ => {
            unregister_thumb(thumb);
            return 0;
        }
    }
    let props = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
        rcDestination: dest_rect,
        opacity: 255,
        fVisible: true.into(),
        ..Default::default()
    };
    // SAFETY: thumb just registered above; props lives until end of fn.
    let _ = unsafe { DwmUpdateThumbnailProperties(thumb, &props) };
    thumb
}

/// Inverse of [`register_thumb`]. Idempotent on a `0` handle.
fn unregister_thumb(thumb: isize) {
    if thumb == 0 {
        return;
    }
    // SAFETY: caller passed an HTHUMBNAIL we registered earlier.
    let _ = unsafe { DwmUnregisterThumbnail(thumb) };
}

// ---- wnd_proc / paint ------------------------------------------------------

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // A close request aimed at the overlay must not destroy it; the
        // display listener turns it into a daemon shutdown.
        WM_CLOSE => LRESULT(0),
        WM_PAINT => {
            // SAFETY: hwnd valid; ps is a valid out-param.
            unsafe { handle_paint(hwnd) };
            LRESULT(0)
        }
        WM_ERASEBKGND => {
            // We paint every visible pixel ourselves in WM_PAINT; the
            // OS-default erase would just create flicker.
            LRESULT(1)
        }
        WM_DESTROY => LRESULT(0),
        // Clicks pick a cell without the overlay taking focus.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            pick_at(hwnd, x, y);
            LRESULT(0)
        }
        // SAFETY: DefWindowProcW is the documented fallback handler.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// A click at (`x`, `y`) in the overlay: highlight the cell under it
/// (or its title) and ask the daemon to confirm it.
fn pick_at(hwnd: HWND, x: i32, y: i32) {
    let show_titles = config_snapshot().show_titles;
    let picked = {
        let mut guard = SESSION.lock();
        let Some(s) = guard.as_mut() else { return };
        let below = if show_titles {
            dwmend_platform::dpi::scale(BAND_SPACING + TITLE_BAND_H, s.dpi)
        } else {
            0
        };
        let hit = s.cells.iter().position(|c| {
            x >= c.rect.left && x < c.rect.right && y >= c.rect.top && y < c.rect.bottom + below
        });
        if let Some(i) = hit {
            s.highlight_idx = i;
        }
        hit.is_some()
    };
    if !picked {
        return;
    }
    // SAFETY: hwnd is the overlay, on this thread.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    if let Some(tx) = COMMAND_TX.lock().as_ref() {
        let _ = tx.send(Command::PeekConfirm);
    }
}

unsafe fn handle_paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: hwnd valid; ps is a valid out-param.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_invalid() {
        return;
    }

    let cfg = config_snapshot();
    let session = SESSION.lock();

    // Background fill — covers everything DWM doesn't repaint.
    let client_rc = ps.rcPaint;
    // SAFETY: CreateSolidBrush is a pure GDI allocator.
    let bg_brush = unsafe { CreateSolidBrush(COLORREF(cfg.background)) };
    if !bg_brush.is_invalid() {
        // SAFETY: bg_brush valid; client_rc populated by BeginPaint.
        let _ = unsafe { FillRect(hdc, &client_rc, HBRUSH(bg_brush.0)) };
        // SAFETY: handle from our own CreateSolidBrush.
        let _ = unsafe { DeleteObject(HGDIOBJ(bg_brush.0)) };
    }

    if let Some(s) = session.as_ref() {
        let px = |v: i32| dwmend_platform::dpi::scale(v, s.dpi);
        let font = font_for(s.dpi);

        // Cards for windows DWM has no thumbnail of: a lighter panel
        // with the window's icon in the middle.
        // SAFETY: CreateSolidBrush is a pure GDI allocator.
        let card_brush =
            unsafe { CreateSolidBrush(COLORREF(blend(cfg.background, cfg.foreground, 0.12))) };
        for cell in s.cells.iter().filter(|c| c.thumb == 0) {
            if !card_brush.is_invalid() {
                // SAFETY: brush valid; rect is plain data.
                let _ = unsafe { FillRect(hdc, &cell.rect, HBRUSH(card_brush.0)) };
            }
            if cell.icon != 0 {
                let r = cell.rect;
                let size = px(CARD_ICON).min((r.bottom - r.top) * 2 / 3).max(0);
                let x = r.left + (r.right - r.left - size) / 2;
                let y = r.top + (r.bottom - r.top - size) / 2;
                // SAFETY: the icon belongs to a live window's process; a
                // stale handle just fails to draw.
                let _ = unsafe {
                    DrawIconEx(
                        hdc,
                        x,
                        y,
                        HICON(cell.icon as *mut _),
                        size,
                        size,
                        0,
                        None,
                        DI_NORMAL,
                    )
                };
            }
        }
        if !card_brush.is_invalid() {
            // SAFETY: handle from our own CreateSolidBrush.
            let _ = unsafe { DeleteObject(HGDIOBJ(card_brush.0)) };
        }

        // Highlight ring around the focused cell. Drawn before
        // titles so the title text overlays the ring (matters when
        // the title sits within the highlight band).
        if let Some(cell) = s.cells.get(s.highlight_idx) {
            unsafe {
                draw_highlight_ring(hdc, cell.rect, cfg.highlight, px(HIGHLIGHT_THICKNESS));
            }
        }

        // Workspace labels, in the highlight colour for the one holding
        // the highlighted cell.
        if !s.labels.is_empty() {
            // SAFETY: font alive; restored below.
            let old_font = unsafe { SelectObject(hdc, HGDIOBJ(font as *mut _)) };
            // SAFETY: hdc valid.
            unsafe {
                SetBkMode(hdc, TRANSPARENT);
            }
            for label in &s.labels {
                let color = if label.cells.contains(&s.highlight_idx) {
                    cfg.highlight
                } else {
                    cfg.foreground
                };
                // SAFETY: hdc valid; font selected.
                unsafe {
                    draw_text_centered(
                        hdc,
                        label.rect,
                        &label.text,
                        color,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                }
            }
            // SAFETY: restoring the previous font.
            unsafe {
                SelectObject(hdc, old_font);
            }
        }

        // Titles below each cell.
        if cfg.show_titles {
            // SAFETY: font is alive (cache holds it); SelectObject
            // returns the previously-selected font for restoration.
            let old_font = unsafe { SelectObject(hdc, HGDIOBJ(font as *mut _)) };
            // SAFETY: hdc valid.
            unsafe {
                SetBkMode(hdc, TRANSPARENT);
            }
            for (i, cell) in s.cells.iter().enumerate() {
                let title_rect = RECT {
                    left: cell.rect.left,
                    top: cell.rect.bottom + px(BAND_SPACING),
                    right: cell.rect.right,
                    bottom: cell.rect.bottom + px(BAND_SPACING) + px(TITLE_BAND_H),
                };
                let color = if i == s.highlight_idx {
                    cfg.highlight
                } else {
                    cfg.foreground
                };
                // SAFETY: hdc valid; font selected for whole paint.
                unsafe {
                    draw_text_centered(
                        hdc,
                        title_rect,
                        &cell.title,
                        color,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    );
                }
            }
            // SAFETY: restoring previously-selected font.
            unsafe {
                SelectObject(hdc, old_font);
            }
        }

        // Footer hint.
        // SAFETY: font alive.
        let old_font = unsafe { SelectObject(hdc, HGDIOBJ(font as *mut _)) };
        // SAFETY: hdc valid.
        unsafe {
            SetBkMode(hdc, TRANSPARENT);
        }
        let footer_rc = RECT {
            left: client_rc.left,
            top: client_rc.bottom - px(FOOTER_BAND_H) - px(BAND_SPACING),
            right: client_rc.right,
            bottom: client_rc.bottom - px(BAND_SPACING),
        };
        let footer = format!(
            "[{}/{}]  Arrows move  Enter focus  Esc dismiss",
            s.highlight_idx + 1,
            s.cells.len()
        );
        // SAFETY: hdc valid; font selected.
        unsafe {
            draw_text_centered(
                hdc,
                footer_rc,
                &footer,
                cfg.foreground,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        // SAFETY: restoring font.
        unsafe {
            SelectObject(hdc, old_font);
        }
    }

    // SAFETY: hwnd valid; ps from BeginPaint.
    let _ = unsafe { EndPaint(hwnd, &ps) };
    // Ignore unused for clarity in this branchy function.
    let _ = (hwnd, OVERLAY_RADIUS); // silence unused warning when radius is unused
}

unsafe fn draw_highlight_ring(hdc: HDC, target: RECT, color: u32, thickness: i32) {
    // Build a thick rectangle ring by drawing N concentric rects
    // (cheap, no need for a region or pen path). Width comes from
    // `thickness` so the ring sits flush against the
    // thumbnail's edge.
    // SAFETY: pure GDI allocators.
    let pen = unsafe { CreatePen(PS_SOLID, thickness, COLORREF(color)) };
    let null_brush = unsafe { GetStockObject(NULL_BRUSH) };
    // SAFETY: hdc valid; pen + null_brush valid.
    let old_pen = unsafe { SelectObject(hdc, HGDIOBJ(pen.0)) };
    let old_brush = unsafe { SelectObject(hdc, null_brush) };
    // Inflate by half the pen width so the ring sits *outside* the
    // thumbnail rather than clipping into it.
    let inset = thickness / 2 + 1;
    // SAFETY: hdc valid; coordinates derived from caller's RECT.
    let _ = unsafe {
        Rectangle(
            hdc,
            target.left - inset,
            target.top - inset,
            target.right + inset,
            target.bottom + inset,
        )
    };
    // SAFETY: restoring original objects.
    unsafe {
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
    }
    // SAFETY: pen handle from our own CreatePen.
    let _ = unsafe { DeleteObject(HGDIOBJ(pen.0)) };
}

unsafe fn draw_text_centered(
    hdc: HDC,
    rect: RECT,
    s: &str,
    color: u32,
    flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    // SAFETY: caller has selected a valid font.
    unsafe { SetTextColor(hdc, COLORREF(color)) };
    let mut wide: Vec<u16> = s.encode_utf16().collect();
    let mut text_rc = rect;
    // SAFETY: hdc valid; wide and text_rc are valid out-params.
    unsafe {
        DrawTextW(hdc, &mut wide, &mut text_rc, flags);
    }
}

/// The shared title font at `dpi`, created on first use on the peek thread.
fn font_for(dpi: u32) -> isize {
    let mut fonts = FONTS.lock();
    if let Some(&(_, font)) = fonts.iter().find(|(d, _)| *d == dpi) {
        return font;
    }
    let mut face = utf16(b"Segoe UI Variable\0");
    // SAFETY: CreateFontW is a pure GDI allocator; returns 0 on
    // failure which the caller treats as "use default font".
    let font = unsafe {
        CreateFontW(
            dwmend_platform::dpi::scale(FONT_PX, dpi),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::FONT_CHARSET(0),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            PROOF_QUALITY,
            0,
            PCWSTR(face.as_mut_ptr()),
        )
    };
    let raw = font.0 as isize;
    fonts.push((dpi, raw));
    raw
}

// ---- tests -----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_wraps_at_both_ends() {
        // Stand up a session manually so we don't have to spin up
        // the Win32 listener thread for a pure-state test.
        *SESSION.lock() = Some(Session {
            cells: vec![
                Cell {
                    window_id: WindowId(1),
                    title: "a".into(),
                    rect: RECT::default(),
                    thumb: 0,
                    icon: 0,
                },
                Cell {
                    window_id: WindowId(2),
                    title: "b".into(),
                    rect: RECT::default(),
                    thumb: 0,
                    icon: 0,
                },
                Cell {
                    window_id: WindowId(3),
                    title: "c".into(),
                    rect: RECT::default(),
                    thumb: 0,
                    icon: 0,
                },
            ],
            labels: Vec::new(),
            highlight_idx: 0,
            dpi: 96,
        });

        cycle(1);
        assert_eq!(SESSION.lock().as_ref().unwrap().highlight_idx, 1);
        cycle(1);
        assert_eq!(SESSION.lock().as_ref().unwrap().highlight_idx, 2);
        // Forward off the end wraps to 0.
        cycle(1);
        assert_eq!(SESSION.lock().as_ref().unwrap().highlight_idx, 0);
        // Backward off 0 wraps to last.
        cycle(-1);
        assert_eq!(SESSION.lock().as_ref().unwrap().highlight_idx, 2);

        // Reset so other tests / runs aren't affected.
        *SESSION.lock() = None;
    }

    #[test]
    fn confirm_returns_the_highlighted_window_and_closes_peek() {
        *SESSION.lock() = Some(Session {
            cells: vec![Cell {
                window_id: WindowId(42),
                title: "x".into(),
                rect: RECT::default(),
                thumb: 0,
                icon: 0,
            }],
            labels: Vec::new(),
            highlight_idx: 0,
            dpi: 96,
        });
        // Not open: nothing to confirm, even with a stale session.
        assert_eq!(confirm(), None);

        OPEN.store(true, Ordering::SeqCst);
        assert!(is_open());
        // confirm() posts a thread message then returns the pick;
        // when LISTENER_TID is 0 (no live thread in unit tests) the
        // post is silently skipped, which is fine for this test.
        assert_eq!(confirm(), Some(WindowId(42)));
        assert!(!is_open());
        // The peek thread clears the session; there's none in tests.
        *SESSION.lock() = None;
    }

    #[test]
    fn config_round_trip() {
        let cfg = PeekConfig::default();
        assert!(cfg.enabled);
        assert!(cfg.width_ratio > 0.0 && cfg.width_ratio <= 1.0);
        assert!(cfg.cell_min_w < cfg.cell_max_w);
    }

    fn spec(max_h: i32) -> GridSpec {
        GridSpec {
            max_w: 1000,
            max_h,
            gap: 10,
            cell_min_w: 100,
            cell_max_w: 200,
            aspect: 2.0,
            title_h: 0,
            label_h: 0,
        }
    }

    fn rect(left: i32, top: i32, w: i32, h: i32) -> RECT {
        RECT {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }

    #[test]
    fn grid_wraps_onto_rows_of_the_widest_cells() {
        // 200 px cells: 4 fit in 1000 px, so 12 cells make 3 rows.
        let g = layout_grid(&[12], spec(10_000));
        assert_eq!(g.cells[0], rect(0, 0, 200, 100));
        assert_eq!(g.cells[3], rect(630, 0, 200, 100));
        assert_eq!(g.cells[4], rect(0, 110, 200, 100));
        assert_eq!((g.w, g.h), (830, 320));
    }

    #[test]
    fn grid_shrinks_cells_until_the_rows_fit_the_height() {
        // 3 rows of 200 px cells are 320 px tall. At 158 px, 6 fit a
        // row, and 2 rows are 168 px.
        let g = layout_grid(&[12], spec(220));
        assert_eq!(g.cells[0], rect(0, 0, 158, 79));
        assert_eq!(g.cells[6], rect(0, 89, 158, 79));
        assert_eq!(g.h, 168);
    }

    #[test]
    fn grid_goes_below_the_minimum_width_only_when_it_must() {
        let g = layout_grid(&[40], spec(200));
        let w = g.cells[0].right - g.cells[0].left;
        assert!((50..100).contains(&w), "{w}");
        assert!(g.h <= 200);
    }

    #[test]
    fn grid_starts_each_group_on_a_new_row_under_its_label() {
        let spec = GridSpec {
            title_h: 10,
            label_h: 20,
            ..spec(10_000)
        };
        let g = layout_grid(&[2, 1], spec);
        assert_eq!(g.labels[0], rect(0, 0, 410, 20));
        assert_eq!(g.cells[1], rect(210, 20, 200, 100));
        // Below the first row and its titles, a gap, then the label.
        assert_eq!(g.labels[1], rect(0, 140, 410, 20));
        assert_eq!(g.cells[2], rect(0, 160, 200, 100));
        assert_eq!((g.w, g.h), (410, 270));
    }

    #[test]
    fn step_moves_through_the_grid_and_wraps() {
        // Two rows: 3 cells, then 2.
        let r = [
            rect(0, 0, 100, 50),
            rect(110, 0, 100, 50),
            rect(220, 0, 100, 50),
            rect(0, 60, 100, 50),
            rect(110, 60, 100, 50),
        ];
        assert_eq!(step(&r, 2, Direction::Right), 3);
        assert_eq!(step(&r, 4, Direction::Right), 0);
        assert_eq!(step(&r, 0, Direction::Left), 4);
        // Down from the end of a longer row lands on the nearest cell.
        assert_eq!(step(&r, 2, Direction::Down), 4);
        assert_eq!(step(&r, 4, Direction::Down), 1);
        assert_eq!(step(&r, 0, Direction::Up), 3);

        // On one row, up and down step back and forward.
        let one = &r[..3];
        assert_eq!(step(one, 0, Direction::Up), 2);
        assert_eq!(step(one, 0, Direction::Down), 1);
    }
}
