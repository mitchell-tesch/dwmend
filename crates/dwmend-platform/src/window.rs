//! `Window` — a thin safe wrapper around an HWND.
//!
//! HWNDs are stored as `isize` so the type is `Send + Sync` and we never have
//! to wrestle with `windows::Win32::Foundation::HWND` (which is itself a
//! transparent isize-wrapper but the borrow checker would treat it as a
//! raw pointer in some contexts).
//!
//! All getters return `Result<T>` so callers can tell "window died mid-call"
//! from "window is in a weird state".

use crate::dwm;
use crate::rect::ToRect;
use crate::{Rect, Result};
use color_eyre::eyre::eyre;
use std::sync::OnceLock;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GA_ROOTOWNER, GCLP_HICON, GCLP_HICONSM, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor,
    GetClassLongPtrW, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, ICON_BIG, ICON_SMALL, ICON_SMALL2,
    IsIconic, IsWindow, IsWindowVisible, IsZoomed, PostMessageW, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    SW_HIDE, SW_RESTORE, SW_SHOWNOACTIVATE, SendMessageTimeoutW, SetForegroundWindow,
    ShowWindowAsync, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_GETICON, WS_CAPTION,
};
use windows::core::PWSTR;

/// Identifier-only HWND wrapper. Cheap to copy, `Send + Sync`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Window(pub isize);

impl Window {
    #[inline]
    pub fn from_hwnd(hwnd: HWND) -> Self {
        Self(hwnd.0 as isize)
    }

    #[inline]
    pub fn hwnd(self) -> HWND {
        HWND(self.0 as *mut std::ffi::c_void)
    }

    // ---- liveness / state ------------------------------------------------

    pub fn is_alive(self) -> bool {
        // SAFETY: IsWindow is safe with any HWND value.
        unsafe { IsWindow(Some(self.hwnd())).as_bool() }
    }

    pub fn is_visible(self) -> bool {
        // SAFETY: IsWindowVisible is safe with any HWND.
        unsafe { IsWindowVisible(self.hwnd()).as_bool() }
    }

    pub fn is_minimized(self) -> bool {
        unsafe { IsIconic(self.hwnd()).as_bool() }
    }

    pub fn is_maximized(self) -> bool {
        unsafe { IsZoomed(self.hwnd()).as_bool() }
    }

    pub fn style(self) -> WINDOW_STYLE {
        // GetWindowLongPtrW returns 0 on failure; that's an invalid style we
        // treat as "no flags set" which is the safe-conservative interpretation.
        // SAFETY: GWL_STYLE is a valid index for GetWindowLongPtrW.
        let v = unsafe { GetWindowLongPtrW(self.hwnd(), GWL_STYLE) };
        WINDOW_STYLE(v as u32)
    }

    pub fn ex_style(self) -> WINDOW_EX_STYLE {
        let v = unsafe { GetWindowLongPtrW(self.hwnd(), GWL_EXSTYLE) };
        WINDOW_EX_STYLE(v as u32)
    }

    /// The top-most owner-less ancestor. Used for filtering: dialogs/popups
    /// owned by an app usually shouldn't be tiled.
    pub fn owner(self) -> Option<Window> {
        // SAFETY: GetWindow is safe; null return → no owner.
        let owner = unsafe { GetWindow(self.hwnd(), GW_OWNER) };
        match owner {
            Ok(h) if !h.is_invalid() => Some(Self::from_hwnd(h)),
            _ => None,
        }
    }

    /// Root ancestor, walking owner+parent chain.
    pub fn root(self) -> Window {
        // SAFETY: GetAncestor with GA_ROOT is safe.
        let h = unsafe { GetAncestor(self.hwnd(), GA_ROOT) };
        if h.is_invalid() {
            self
        } else {
            Self::from_hwnd(h)
        }
    }

    /// The window at the top of the owner chain, e.g. the app window a
    /// dialog belongs to; the window itself if nothing owns it.
    pub fn root_owner(self) -> Window {
        // SAFETY: GetAncestor with GA_ROOTOWNER is safe for any HWND.
        let h = unsafe { GetAncestor(self.hwnd(), GA_ROOTOWNER) };
        if h.is_invalid() {
            self
        } else {
            Self::from_hwnd(h)
        }
    }

    // ---- identification --------------------------------------------------

    pub fn title(self) -> Result<String> {
        let mut buf = [0u16; 512];
        // SAFETY: buf is a valid slice, len fits in i32.
        let len = unsafe { GetWindowTextW(self.hwnd(), &mut buf) };
        if len <= 0 {
            // Empty title is normal (e.g. for tray helpers) — return empty
            // string rather than an error so callers can pattern-match.
            return Ok(String::new());
        }
        Ok(String::from_utf16_lossy(&buf[..len as usize]))
    }

    pub fn class(self) -> Result<String> {
        let mut buf = [0u16; 256];
        // SAFETY: buf is a valid slice.
        let len = unsafe { GetClassNameW(self.hwnd(), &mut buf) };
        if len <= 0 {
            return Err(eyre!("GetClassNameW returned no data"));
        }
        Ok(String::from_utf16_lossy(&buf[..len as usize]))
    }

    pub fn process_id(self) -> u32 {
        let mut pid: u32 = 0;
        // SAFETY: pid is a valid out-param; thread id is discarded.
        let _tid = unsafe { GetWindowThreadProcessId(self.hwnd(), Some(&mut pid)) };
        pid
    }

    /// Full path of the owning process's executable, or empty on failure.
    /// We never bubble this as an error because many windows belong to system
    /// processes we can't open — that's expected.
    pub fn exe_path(self) -> String {
        let Some(process) = open_process(self.process_id()) else {
            return String::new();
        };
        // QueryFullProcessImageNameW only needs PROCESS_QUERY_LIMITED_INFORMATION,
        // which Windows grants for elevated processes too. (GetModuleFileNameExW
        // also needed PROCESS_VM_READ, which is denied across integrity levels,
        // so elevated apps used to come back with an empty exe name.)
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` is writable for `len` UTF-16 units; on success the call
        // stores the number of units written (excluding the NUL) in `len`.
        let queried = unsafe {
            QueryFullProcessImageNameW(
                process.0,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        };
        if queried.is_err() || len == 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }

    /// When the owning process started, in `FILETIME` ticks. Windows reuses
    /// process ids and window handles, but a process id plus its start time
    /// identifies one process for good.
    pub fn process_start_time(self) -> Option<u64> {
        let process = open_process(self.process_id())?;
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: `process` is a valid handle with PROCESS_QUERY_LIMITED_INFORMATION;
        // all four out-params are valid FILETIMEs.
        unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) }
            .ok()?;
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    /// Whether the window belongs to a process running at a higher integrity
    /// level than DWMend — typically an app started "as administrator" while
    /// DWMend itself is not elevated. Windows' User Interface Privilege
    /// Isolation stops lower-integrity processes from moving, hiding or
    /// messaging such windows, so DWMend can't manage them.
    ///
    /// Returns `false` when either level can't be read, so a failed query
    /// never stops an ordinary window from being managed.
    pub fn has_higher_integrity_than_self(self) -> bool {
        let Some(own) = own_integrity_level() else {
            return false;
        };
        let Some(process) = open_process(self.process_id()) else {
            return false;
        };
        integrity_level(process.0).is_some_and(|level| level > own)
    }

    /// Just the file name (basename) of the executable, e.g. `"Spotify.exe"`.
    pub fn exe_name(self) -> String {
        let path = self.exe_path();
        std::path::Path::new(&path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    // ---- geometry --------------------------------------------------------

    pub fn rect(self) -> Result<Rect> {
        let mut r = RECT::default();
        // SAFETY: r is a valid out-param.
        unsafe {
            GetWindowRect(self.hwnd(), &mut r).map_err(|e| eyre!("GetWindowRect failed: {e}"))?;
        }
        Ok(r.to_rect())
    }

    /// The *visual* rectangle of the window — the bounds users actually see.
    ///
    /// Prefers `DWMWA_EXTENDED_FRAME_BOUNDS` (excludes the invisible
    /// shadow / resize-handle margins DWM adds outside the chrome). Falls
    /// back to `GetWindowRect` if DWM rejects the call (non-composited
    /// windows, very old apps). Use this for any overlay that should hug
    /// the visible frame; use `rect()` when you need the full HWND rect
    /// (e.g. for hit-testing or `SetWindowPos`).
    pub fn visual_rect(self) -> Result<Rect> {
        match dwm::extended_frame_bounds(self.hwnd()) {
            Ok(r) => Ok(r.to_rect()),
            Err(_) => self.rect(),
        }
    }

    // ---- DWM-mediated state ---------------------------------------------

    /// Set the per-window flag that suppresses OS slide/fade animations. Call
    /// once when DWMend first decides to manage the window (and again whenever
    /// the OS resets it, which empirically happens on un-minimise).
    pub fn disable_transitions(self) -> Result<()> {
        dwm::disable_transitions(self.hwnd())
    }

    /// Hide this window so it can be removed from the active workspace.
    ///
    /// **Why `ShowWindowAsync(SW_HIDE)` and not `DwmSetWindowAttribute(DWMWA_CLOAK)`?**
    /// On Windows 11 the DWM cloak SET path now returns `E_ACCESSDENIED
    /// (0x80070005)` for any HWND outside the calling process — confirmed
    /// against Chromium-based apps (VS Code, Vivaldi, Edge). The Get path
    /// (`DWMWA_CLOAKED`) still works cross-process, which is why we keep
    /// using it for the `is_cloaked_by_shell` virtual-desktop check.
    ///
    /// `ShowWindowAsync` posts `WM_SHOWWINDOW` into the target window's
    /// thread queue, which requires no elevation and is honoured by every
    /// well-behaved app. The visible side-effect — the window leaves the
    /// taskbar while hidden — matches user expectations for workspaces
    /// (windows on another workspace shouldn't appear in the taskbar of
    /// the current one).
    pub fn hide(self) -> Result<()> {
        // SAFETY: ShowWindowAsync is safe with any HWND; SW_HIDE is a
        // documented command. The Async variant queues the message on the
        // target thread instead of calling into it synchronously, which is
        // what makes this work cross-process.
        unsafe {
            ShowWindowAsync(self.hwnd(), SW_HIDE)
                .ok()
                .map_err(|e| eyre!("ShowWindowAsync(SW_HIDE) failed: {e}"))
        }
    }

    /// Counterpart to [`hide`](Self::hide): make the window visible again
    /// without stealing focus (uses `SW_SHOWNOACTIVATE`).
    pub fn show(self) -> Result<()> {
        // SAFETY: ShowWindowAsync is safe with any HWND.
        unsafe {
            ShowWindowAsync(self.hwnd(), SW_SHOWNOACTIVATE)
                .ok()
                .map_err(|e| eyre!("ShowWindowAsync(SW_SHOWNOACTIVATE) failed: {e}"))
        }
    }

    pub fn is_cloaked_by_shell(self) -> bool {
        dwm::is_cloaked_by_shell(self.hwnd())
    }

    /// Whether the app has made this window full screen: see
    /// [`is_fullscreen_shape`].
    pub fn is_fullscreen(self) -> bool {
        if self.is_minimized() {
            return false;
        }
        let Ok(rect) = self.rect() else {
            return false;
        };
        let Some(monitor) = crate::monitor::at(rect) else {
            return false;
        };
        is_fullscreen_shape(self.style().0, rect, monitor.bounds)
    }

    /// Cloaked for any reason; see [`dwm::is_cloaked`].
    pub fn is_cloaked(self) -> bool {
        dwm::is_cloaked(self.hwnd())
    }

    // ---- focus / restore / close ----------------------------------------

    pub fn restore(self) -> Result<()> {
        // SAFETY: ShowWindowAsync is safe with any HWND.
        unsafe {
            ShowWindowAsync(self.hwnd(), SW_RESTORE)
                .ok()
                .map_err(|e| eyre!("ShowWindowAsync(RESTORE) failed: {e}"))
        }
    }

    /// Bring window to foreground. UAC-elevated foreground windows may reject
    /// this and that is expected — log and continue at the caller.
    pub fn focus(self) -> Result<()> {
        unsafe {
            SetForegroundWindow(self.hwnd())
                .ok()
                .map_err(|e| eyre!("SetForegroundWindow failed: {e}"))
        }
    }

    /// The window's icon (an `HICON`, owned by its process; don't destroy
    /// it), or `None` if it has none. Asks the window first, giving up after
    /// 50 ms or at once if it's hung, then falls back to its class icon.
    pub fn icon(self) -> Option<isize> {
        for kind in [ICON_BIG, ICON_SMALL2, ICON_SMALL] {
            let mut icon = 0usize;
            // SAFETY: WM_GETICON takes no pointers; `icon` is a valid out-param.
            let sent = unsafe {
                SendMessageTimeoutW(
                    self.hwnd(),
                    WM_GETICON,
                    WPARAM(kind as usize),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    50,
                    Some(&mut icon),
                )
            };
            if sent.0 == 0 {
                break; // hung or gone: don't wait on it again
            }
            if icon != 0 {
                return Some(icon as isize);
            }
        }
        [GCLP_HICON, GCLP_HICONSM].into_iter().find_map(|index| {
            // SAFETY: GetClassLongPtrW is safe with any HWND.
            let icon = unsafe { GetClassLongPtrW(self.hwnd(), index) };
            (icon != 0).then_some(icon as isize)
        })
    }

    /// Politely ask the window to close (sends `WM_CLOSE`).
    pub fn close(self) -> Result<()> {
        // SAFETY: PostMessageW is safe for any HWND.
        unsafe {
            PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0))
                .map_err(|e| eyre!("PostMessage(WM_CLOSE) failed: {e}"))
        }
    }
}

/// A window with `style` and window rect `rect` is full screen when it has
/// no title bar and covers the whole of `monitor` (the bounds of the monitor
/// it's mostly on). A maximised window keeps its caption, so it never counts.
pub fn is_fullscreen_shape(style: u32, rect: Rect, monitor: Rect) -> bool {
    let has_caption = style & WS_CAPTION.0 == WS_CAPTION.0;
    !has_caption
        && rect.left() <= monitor.left()
        && rect.top() <= monitor.top()
        && rect.right() >= monitor.right()
        && rect.bottom() >= monitor.bottom()
}

/// The current foreground window, or `None` if there is none (e.g. lock screen).
pub fn foreground() -> Option<Window> {
    // SAFETY: GetForegroundWindow takes no args and always returns safely.
    let h = unsafe { GetForegroundWindow() };
    if h.is_invalid() {
        None
    } else {
        Some(Window::from_hwnd(h))
    }
}

/// The mouse pointer's position in physical screen pixels.
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = windows::Win32::Foundation::POINT::default();
    // SAFETY: `pt` is a valid out-param.
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) }
        .ok()
        .map(|()| (pt.x, pt.y))
}

/// Kernel handle closed on drop.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this module and is closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Open `pid` with `PROCESS_QUERY_LIMITED_INFORMATION`, the one right Windows
/// grants across integrity levels.
fn open_process(pid: u32) -> Option<OwnedHandle> {
    if pid == 0 {
        return None;
    }
    // SAFETY: OpenProcess has no memory-safety preconditions; failure is an Err.
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .ok()
        .map(OwnedHandle)
}

/// DWMend's own integrity level, read once.
fn own_integrity_level() -> Option<u32> {
    static OWN: OnceLock<Option<u32>> = OnceLock::new();
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing.
    *OWN.get_or_init(|| integrity_level(unsafe { GetCurrentProcess() }))
}

/// Mandatory integrity level of a process (`0x2000` medium, `0x3000` high,
/// ...): the last sub-authority of its token's integrity label SID.
fn integrity_level(process: HANDLE) -> Option<u32> {
    let mut raw_token = HANDLE::default();
    // SAFETY: `process` is a valid process handle; `raw_token` is a valid out-param.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw_token) }.ok()?;
    let token = OwnedHandle(raw_token);

    let mut needed = 0u32;
    // SAFETY: size query with no buffer; it fails with ERROR_INSUFFICIENT_BUFFER
    // and reports the required size in `needed`.
    let _ = unsafe { GetTokenInformation(token.0, TokenIntegrityLevel, None, 0, &mut needed) };
    if needed == 0 {
        return None;
    }
    // u64 storage keeps the TOKEN_MANDATORY_LABEL (which starts with a pointer) aligned.
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: `buf` provides at least `needed` writable bytes.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .ok()?;
    // SAFETY: on success the buffer starts with a TOKEN_MANDATORY_LABEL whose
    // SID points into the same buffer, which outlives every read below.
    let sid = unsafe { &*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>() }
        .Label
        .Sid;
    if sid.0.is_null() {
        return None;
    }
    // SAFETY: `sid` is a valid SID; the sub-authority index is below its count.
    unsafe {
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{WS_OVERLAPPEDWINDOW, WS_POPUP};

    const MONITOR: Rect = Rect::new(3440, 247, 1920, 1200);

    #[test]
    fn a_captionless_window_covering_its_monitor_is_fullscreen() {
        assert!(is_fullscreen_shape(WS_POPUP.0, MONITOR, MONITOR));
        // Games often overshoot the monitor slightly.
        let bigger = Rect::new(3439, 246, 1922, 1202);
        assert!(is_fullscreen_shape(WS_POPUP.0, bigger, MONITOR));
    }

    #[test]
    fn a_maximised_window_with_a_caption_is_not_fullscreen() {
        // A maximised window's rect overhangs its monitor by the frame.
        let maximised = Rect::new(3433, 240, 1934, 1214);
        assert!(!is_fullscreen_shape(
            WS_OVERLAPPEDWINDOW.0,
            maximised,
            MONITOR
        ));
    }

    #[test]
    fn a_captionless_window_short_of_the_monitor_is_not_fullscreen() {
        let tile = Rect::new(3448, 283, 1904, 1156);
        assert!(!is_fullscreen_shape(WS_POPUP.0, tile, MONITOR));
    }
}
