//! Registers each status bar as a Windows app bar, the way the taskbar is
//! one, so the shell takes the bar out of its monitor's work area. Windows
//! DWMend doesn't manage, such as a maximised Spotify, then stop at the bar
//! instead of sliding under it, and DWMend's own layout reads the reduced
//! work area like any other.
//!
//! Every call here goes through `SHAppBarMessage`, which waits on Explorer.
//! While it waits, the bar thread still handles messages sent to the bars,
//! so callers must not hold the bar map's lock (`WM_PAINT` takes it).

use dwmend_platform::Rect;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Shell::{
    ABE_TOP, ABM_ACTIVATE, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABM_WINDOWPOSCHANGED,
    APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_TOPMOST, SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SetWindowPos, WM_USER,
};

/// Message the shell sends a bar about app-bar events (`ABN_*` in `wParam`).
pub const CALLBACK: u32 = WM_USER + 10;

struct AppBar {
    /// Bounds of the monitor the bar sits at the top of.
    monitor: Rect,
    height: i32,
    /// Where the shell placed it, once registered.
    placed: Option<Rect>,
}

/// Bar HWND → its app-bar state.
static BARS: Mutex<BTreeMap<isize, AppBar>> = Mutex::new(BTreeMap::new());

/// Put `hwnd` at the top of `monitor`, `height` tall, registered with the
/// shell as an app bar so the work area leaves room for it. Without
/// Explorer (registration fails) it's just placed there, and
/// [`reserves`] says so.
pub fn place(hwnd: HWND, monitor: Rect, height: i32) {
    let key = hwnd.0 as isize;
    let registered = {
        let mut bars = BARS.lock();
        let bar = bars.entry(key).or_insert(AppBar {
            monitor,
            height,
            placed: None,
        });
        bar.monitor = monitor;
        bar.height = height;
        bar.placed.is_some()
    };
    let registered = registered || register(hwnd);
    let wanted = Rect::new(monitor.x, monitor.y, monitor.w, height);
    let rect = if registered {
        let rect = query_pos(hwnd, wanted, height);
        let previous = BARS.lock().get(&key).and_then(|b| b.placed);
        // Setting an unchanged position would still make the shell notify
        // the other app bars, which then set theirs: endless ping-pong.
        if previous != Some(rect) {
            set_pos(hwnd, rect);
            if let Some(bar) = BARS.lock().get_mut(&key) {
                bar.placed = Some(rect);
            }
        }
        rect
    } else {
        wanted
    };
    // SAFETY: `hwnd` is one of our bars; the flags are documented constants.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            SET_WINDOW_POS_FLAGS(SWP_NOACTIVATE.0),
        )
    };
}

/// Place the bar again where it last was asked to be, e.g. after the shell
/// reports that the taskbar or another app bar moved.
pub fn reposition(hwnd: HWND) {
    let target = BARS
        .lock()
        .get(&(hwnd.0 as isize))
        .map(|b| (b.monitor, b.height));
    if let Some((monitor, height)) = target {
        place(hwnd, monitor, height);
    }
}

/// Register the bar afresh, after Explorer restarted and forgot every app
/// bar. Explorer may also send that broadcast while it still knows the bar,
/// so the old registration is removed first (a no-op if it's gone);
/// otherwise `ABM_NEW` would fail and the bar would look unregistered.
pub fn reregister(hwnd: HWND) {
    let known = BARS
        .lock()
        .get_mut(&(hwnd.0 as isize))
        .map(|bar| bar.placed = None)
        .is_some();
    if known {
        let mut data = data(hwnd);
        // SAFETY: `data` is a valid APPBARDATA for one of our windows.
        unsafe { SHAppBarMessage(ABM_REMOVE, &mut data) };
    }
    reposition(hwnd);
}

/// Give the bar's space back to the work area, e.g. when the bar is turned
/// off or destroyed. Placing it again re-registers it.
pub fn remove(hwnd: HWND) {
    let was_registered = BARS
        .lock()
        .get_mut(&(hwnd.0 as isize))
        .and_then(|b| b.placed.take())
        .is_some();
    if was_registered {
        let mut data = data(hwnd);
        // SAFETY: `data` is a valid APPBARDATA for one of our windows.
        unsafe { SHAppBarMessage(ABM_REMOVE, &mut data) };
    }
}

/// [`remove`] the bar and forget it, before its window is destroyed.
pub fn forget(hwnd: HWND) {
    remove(hwnd);
    BARS.lock().remove(&(hwnd.0 as isize));
}

/// Whether the shell keeps the bar out of the work area, so DWMend's layout
/// needn't leave room for it.
pub fn reserves(hwnd: isize) -> bool {
    BARS.lock().get(&hwnd).is_some_and(|b| b.placed.is_some())
}

/// Tell the shell a bar was activated or moved, as app bars must.
pub fn notify(hwnd: HWND, activated: bool) {
    if !reserves(hwnd.0 as isize) {
        return;
    }
    let mut data = data(hwnd);
    let message = if activated {
        ABM_ACTIVATE
    } else {
        ABM_WINDOWPOSCHANGED
    };
    // SAFETY: `data` is a valid APPBARDATA for one of our windows.
    unsafe { SHAppBarMessage(message, &mut data) };
}

fn register(hwnd: HWND) -> bool {
    let mut data = data(hwnd);
    data.uCallbackMessage = CALLBACK;
    // SAFETY: `data` is a valid APPBARDATA for one of our windows.
    let ok = unsafe { SHAppBarMessage(ABM_NEW, &mut data) } != 0;
    if !ok {
        tracing::warn!(
            hwnd = format!("{:#x}", hwnd.0 as isize),
            "couldn't register the bar as an app bar; reserving its space in the layout instead"
        );
    }
    ok
}

/// Where the shell lets a top bar go, given the rect it would like.
fn query_pos(hwnd: HWND, wanted: Rect, height: i32) -> Rect {
    let mut data = data(hwnd);
    data.uEdge = ABE_TOP;
    data.rc = RECT {
        left: wanted.left(),
        top: wanted.top(),
        right: wanted.right(),
        bottom: wanted.bottom(),
    };
    // SAFETY: `data` is a valid APPBARDATA; the shell adjusts `rc` in place.
    unsafe { SHAppBarMessage(ABM_QUERYPOS, &mut data) };
    // The shell may move the top down (say, below a top taskbar); keep the
    // bar's own height from there.
    Rect::new(
        data.rc.left,
        data.rc.top,
        data.rc.right - data.rc.left,
        height,
    )
}

fn set_pos(hwnd: HWND, rect: Rect) {
    let mut data = data(hwnd);
    data.uEdge = ABE_TOP;
    data.rc = RECT {
        left: rect.left(),
        top: rect.top(),
        right: rect.right(),
        bottom: rect.bottom(),
    };
    // SAFETY: `data` is a valid APPBARDATA for one of our windows.
    unsafe { SHAppBarMessage(ABM_SETPOS, &mut data) };
    tracing::debug!(
        hwnd = format!("{:#x}", hwnd.0 as isize),
        ?rect,
        "app bar placed"
    );
}

fn data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        lParam: LPARAM(0),
        ..Default::default()
    }
}
