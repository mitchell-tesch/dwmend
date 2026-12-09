//! System-tray icon — `Shell_NotifyIcon` plus a right-click popup menu.
//!
//! ## Threading
//!
//! One dedicated thread owns:
//! * a hidden top-level window, so the icon's callback messages have
//!   somewhere to land. It can't be message-only (`HWND_MESSAGE`): those
//!   don't receive the `TaskbarCreated` broadcast that says Explorer
//!   restarted and the icon must be added again;
//! * the `NIM_ADD` registration of the notify icon;
//! * a `GetMessage` pump that handles `WM_TRAY_CALLBACK` (right-click /
//!   double-click) by showing a `TrackPopupMenu`.
//!
//! Menu selections are pushed onto a `Receiver<TrayAction>` for the daemon
//! to convert into `Command`s on its own select loop. "Open config file",
//! "Open log folder" and "Start with Windows" are handled inline because
//! they never need to touch DWMend state. The config opens in Notepad when
//! no app is associated with `.toml` files.
//!
//! ## Win11 visibility caveat
//!
//! On Windows 11 every newly-registered tray icon defaults to the chevron
//! overflow flyout. The user has to drag it out once for it to be pinned
//! visible. There is no programmatic way for a non-system app to change
//! that default — see the README.

use color_eyre::Result;
use color_eyre::eyre::eyre;
use crossbeam_channel::{Receiver, Sender, unbounded};
use parking_lot::Mutex;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HICON,
    IDI_APPLICATION, LoadIconW, MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, MSGFLT_ALLOW,
    PostMessageW, PostThreadMessageW, RegisterClassExW, RegisterWindowMessageW, SW_SHOWNORMAL,
    SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_LBUTTONDBLCLK, WM_QUIT,
    WM_RBUTTONUP, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

/// Application-defined ID for our single tray icon entry. Must be unique per
/// HWND but we only ever own one icon, so a constant is fine.
const TRAY_ICON_ID: u32 = 1;

/// Resource ID of the application icon that `crates/dwmend/build.rs`
/// embeds into the EXE. Loading this is what gives the tray its
/// dwindle/BSP-style glyph instead of the generic Win32 default.
const IDI_DWMEND_APP: u16 = dwmend_platform::icon::APP_ICON_ID;

/// Callback message the OS posts to our window on tray mouse activity.
/// `WM_APP` is the documented base for app-private messages so it cannot
/// collide with anything else the OS sends.
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;

/// Posted to the tray window by [`set_icon_color`], so the icon is swapped
/// on the tray thread.
const WM_TRAY_RECOLOR: u32 = WM_APP + 2;

// Menu command IDs. Distinct from `WM_APP`-range to avoid confusion when
// reading logs.
const MENU_ID_PAUSE: usize = 100;
const MENU_ID_RELOAD: usize = 101;
const MENU_ID_OPEN_CONFIG: usize = 102;
const MENU_ID_OPEN_LOG_DIR: usize = 103;
const MENU_ID_AUTOSTART: usize = 104;
const MENU_ID_QUIT: usize = 199;

/// What the daemon should do in response to a menu selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    TogglePause,
    ReloadConfig,
    Quit,
}

/// Caller-supplied paths the tray needs in order to handle "Open Config" /
/// "Open Log Folder" without round-tripping through the daemon.
#[derive(Debug, Clone)]
pub struct TrayConfig {
    pub config_path: PathBuf,
    pub log_dir: PathBuf,
}

// ---- module state -----------------------------------------------------------

static EVENT_TX: OnceLock<Sender<TrayAction>> = OnceLock::new();
static LISTENER_TID: AtomicIsize = AtomicIsize::new(0);
static PAUSED: AtomicBool = AtomicBool::new(false);
static CONFIG_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static LOG_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
/// The registered `TaskbarCreated` message, broadcast to top-level windows
/// when the taskbar is created: Explorer restarting, or a DPI change.
/// 0 until the tray thread registers it.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// The colour the icon is drawn in (the accent), or `None` for the
/// icon's own colours. Set by [`set_icon_color`].
static ICON_COLOR: Mutex<Option<u32>> = Mutex::new(None);
/// The recoloured `HICON` the notify icon shows, owned by the tray thread;
/// 0 while it shows a shared, unrecoloured one.
static OWNED_ICON: AtomicIsize = AtomicIsize::new(0);
/// The tray window, 0 until it exists.
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);

// ---- public API -------------------------------------------------------------

/// Spawn the tray thread and return a receiver for menu actions. Safe to
/// call at most once per process.
pub fn start(cfg: TrayConfig) -> Result<Receiver<TrayAction>> {
    let (tx, rx) = unbounded();
    if EVENT_TX.set(tx).is_err() {
        return Err(eyre!("tray::start called more than once"));
    }
    *CONFIG_PATH.lock() = Some(cfg.config_path);
    *LOG_DIR.lock() = Some(cfg.log_dir);

    std::thread::Builder::new()
        .name("dwmend-tray".into())
        .spawn(run_tray_thread)
        .map_err(|e| eyre!("failed to spawn dwmend-tray thread: {e}"))?;

    Ok(rx)
}

/// Update the "Pause"/"Resume" label shown in the menu. Called by the
/// daemon whenever the pause state flips so the next right-click reflects
/// reality.
pub fn set_paused(p: bool) {
    PAUSED.store(p, Ordering::SeqCst);
}

/// Draw the tray icon in `color` (a `COLORREF`). Before [`start`] this only
/// sets the colour it starts with.
pub fn set_icon_color(color: u32) {
    {
        let mut current = ICON_COLOR.lock();
        if *current == Some(color) {
            return;
        }
        *current = Some(color);
    }
    let hwnd = TRAY_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        // SAFETY: posting to our own window; it ignores the message if it
        // has gone.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(hwnd as *mut _)),
                WM_TRAY_RECOLOR,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
}

/// Cooperative shutdown: post WM_QUIT to the tray thread and wait up to 1 s
/// for it to remove the notify icon. Without the wait the process could end
/// first, leaving a ghost icon until the mouse passes over it. Idempotent.
pub fn stop() {
    let tid = LISTENER_TID.load(Ordering::SeqCst) as u32;
    if tid == 0 {
        return;
    }
    // SAFETY: posting to a thread ID is always safe; if the thread already
    // exited the post fails silently which is fine.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while LISTENER_TID.load(Ordering::SeqCst) != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---- listener thread --------------------------------------------------------

fn run_tray_thread() {
    // SAFETY: GetCurrentThreadId is always safe.
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() } as isize;
    LISTENER_TID.store(tid, Ordering::SeqCst);

    let Some((hwnd, hinst)) = create_tray_window() else {
        tracing::error!("tray: failed to create its window");
        LISTENER_TID.store(0, Ordering::SeqCst);
        return;
    };

    // SAFETY: the name is a static NUL-terminated UTF-16 literal.
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED.store(taskbar_created, Ordering::SeqCst);
    if taskbar_created != 0 {
        // Explorer runs unelevated, so if DWMend is elevated, UIPI would
        // otherwise drop the broadcast.
        // SAFETY: hwnd is our own window; no CHANGEFILTERSTRUCT requested.
        let _ = unsafe { ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, None) };
    }

    if let Err(e) = register_icon(hwnd, hinst) {
        tracing::error!(error = %e, "tray: failed to register notify icon");
        // SAFETY: hwnd is our own window.
        let _ = unsafe { DestroyWindow(hwnd) };
        LISTENER_TID.store(0, Ordering::SeqCst);
        return;
    }
    TRAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    tracing::info!(tid, "tray icon installed");

    // Standard pump. Tray callbacks arrive as WM_TRAY_CALLBACK and are
    // handled in wnd_proc; nothing to dispatch here that DispatchMessageW
    // doesn't already cover.
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out-param.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break;
        }
        // SAFETY: msg is populated.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    TRAY_HWND.store(0, Ordering::SeqCst);
    let _ = unregister_icon(hwnd);
    adopt_icon(HICON::default(), false);
    // SAFETY: hwnd valid.
    let _ = unsafe { DestroyWindow(hwnd) };
    tracing::info!("tray thread exited");
    LISTENER_TID.store(0, Ordering::SeqCst);
}

fn register_icon(hwnd: HWND, hinst: HINSTANCE) -> std::result::Result<(), String> {
    let (icon, owned) = make_icon(hinst)?;
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: icon,
        ..Default::default()
    };
    // Tooltip text — up to 127 chars + NUL.
    let tip: Vec<u16> = "DWMend".encode_utf16().collect();
    for (i, &c) in tip.iter().take(127).enumerate() {
        nid.szTip[i] = c;
    }

    // SAFETY: nid is fully initialised with cbSize set; HWND is our own.
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
    if !ok.as_bool() {
        if owned {
            dwmend_platform::icon::destroy(icon.0 as isize);
        }
        return Err("Shell_NotifyIconW(NIM_ADD) failed".into());
    }
    adopt_icon(icon, owned);
    Ok(())
}

/// The icon to show: the app icon in the colour from [`set_icon_color`]
/// (owned, `true`), or else its own colours or the OS default (shared,
/// `false`). `Shell_NotifyIconW(NIM_ADD)` rejects a null icon, so this
/// always finds one unless even the OS default is missing.
fn make_icon(hinst: HINSTANCE) -> std::result::Result<(HICON, bool), String> {
    let color = *ICON_COLOR.lock();
    if let Some(color) = color
        && let Some(icon) =
            dwmend_platform::icon::tinted_app_icon(dwmend_platform::icon::small_icon_size(), color)
    {
        return Ok((HICON(icon as *mut _), true));
    }
    let custom = PCWSTR(IDI_DWMEND_APP as usize as *const u16);
    // SAFETY: hinst is the EXE; the names are a numeric resource id and a
    // predefined icon.
    let icon = unsafe {
        LoadIconW(Some(hinst), custom)
            .or_else(|_| LoadIconW(Some(hinst), IDI_APPLICATION))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
    }
    .map_err(|e| format!("LoadIconW: {e}"))?;
    Ok((icon, false))
}

/// Note that the notify icon now shows `icon`, freeing the recoloured one
/// it replaced, if any.
fn adopt_icon(icon: HICON, owned: bool) {
    let new = if owned { icon.0 as isize } else { 0 };
    dwmend_platform::icon::destroy(OWNED_ICON.swap(new, Ordering::SeqCst));
}

/// Show the icon in the colour last passed to [`set_icon_color`].
fn recolor_icon(hwnd: HWND) {
    // SAFETY: GetModuleHandleW(None) returns the current EXE.
    let Ok(hmod) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    let Ok((icon, owned)) = make_icon(HINSTANCE(hmod.0)) else {
        return;
    };
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_ICON,
        hIcon: icon,
        ..Default::default()
    };
    // SAFETY: nid is fully initialised with cbSize set; HWND is our own.
    if unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
        adopt_icon(icon, owned);
    } else if owned {
        dwmend_platform::icon::destroy(icon.0 as isize);
    }
}

fn unregister_icon(hwnd: HWND) -> std::result::Result<(), String> {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    // SAFETY: same as NIM_ADD — well-formed struct, our own HWND.
    let ok = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
    if !ok.as_bool() {
        return Err("Shell_NotifyIconW(NIM_DELETE) failed".into());
    }
    Ok(())
}

fn create_tray_window() -> Option<(HWND, HINSTANCE)> {
    let class_name = utf16(b"DwmendTrayIcon\0");
    // SAFETY: GetModuleHandleW(None) returns the current EXE.
    let hinst = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => HINSTANCE(h.0),
        Err(e) => {
            tracing::error!(error = %e, "GetModuleHandleW failed");
            return None;
        }
    };
    let wnd_class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: wnd_class is fully initialised; class_name is null-terminated wstr.
    let atom = unsafe { RegisterClassExW(&wnd_class) };
    if atom == 0 {
        tracing::error!("RegisterClassExW failed for tray");
        return None;
    }
    // SAFETY: parameters are valid; PCWSTR pointers outlive the call.
    // Top-level but never shown; WS_EX_TOOLWINDOW keeps it out of Alt+Tab.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(class_name.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        )
    };
    match hwnd {
        Ok(h) => Some((h, hinst)),
        Err(e) => {
            tracing::error!(error = %e, "CreateWindowExW failed for tray");
            None
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY_CALLBACK => {
            // The low word of lParam is the mouse message that triggered
            // the callback. We open the menu on right-click and on
            // double-left-click (a common QoL convention).
            let mouse_msg = (lparam.0 as u32) & 0xFFFF;
            if mouse_msg == WM_RBUTTONUP || mouse_msg == WM_LBUTTONDBLCLK {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_TRAY_RECOLOR => {
            recolor_icon(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        // Close requests (taskkill, installers) reach every top-level window.
        // The display-change window turns them into a shutdown, which
        // removes the icon; destroying this window first would orphan it.
        WM_CLOSE => LRESULT(0),
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::SeqCst) => {
            readd_icon(hwnd);
            LRESULT(0)
        }
        // SAFETY: DefWindowProcW is the documented fallback.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The taskbar was recreated, which drops our icon if Explorer restarted.
/// After a DPI change the icon may still be there, so remove it first.
fn readd_icon(hwnd: HWND) {
    let _ = unregister_icon(hwnd);
    // SAFETY: GetModuleHandleW(None) returns the current EXE.
    let hinst = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => HINSTANCE(h.0),
        Err(e) => {
            tracing::warn!(error = %e, "tray: GetModuleHandleW failed");
            return;
        }
    };
    match register_icon(hwnd, hinst) {
        Ok(()) => tracing::info!("tray icon re-added after the taskbar was recreated"),
        Err(e) => tracing::warn!(error = %e, "tray: failed to re-add icon"),
    }
}

fn show_menu(hwnd: HWND) {
    // SAFETY: CreatePopupMenu has no preconditions.
    let menu = match unsafe { CreatePopupMenu() } {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(error = %e, "CreatePopupMenu failed");
            return;
        }
    };

    let pause_label = if PAUSED.load(Ordering::SeqCst) {
        utf16(b"Resume\0")
    } else {
        utf16(b"Pause\0")
    };
    let reload_label = utf16(b"Reload Config\0");
    let cfg_label = utf16(b"Open Config File\0");
    let log_label = utf16(b"Open Log Folder\0");
    let autostart_label = utf16(b"Start with Windows\0");
    let autostart_flags = if starts_with_windows() {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let quit_label = utf16(b"Quit\0");

    // SAFETY: menu is a valid HMENU until DestroyMenu; PCWSTR pointers
    // outlive the AppendMenuW calls (we only DestroyMenu at the end).
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING, MENU_ID_PAUSE, PCWSTR(pause_label.as_ptr()));
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_ID_RELOAD,
            PCWSTR(reload_label.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_ID_OPEN_CONFIG,
            PCWSTR(cfg_label.as_ptr()),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_ID_OPEN_LOG_DIR,
            PCWSTR(log_label.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            autostart_flags,
            MENU_ID_AUTOSTART,
            PCWSTR(autostart_label.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_ID_QUIT, PCWSTR(quit_label.as_ptr()));
    }

    // MSDN: the owner window must be foreground for TrackPopupMenu to
    // dismiss on an outside click. Failure is non-fatal — the menu still
    // shows; it just won't auto-dismiss until the user clicks an item.
    let _ = unsafe { SetForegroundWindow(hwnd) };

    let mut pt = POINT::default();
    // SAFETY: pt is a valid out-param.
    let _ = unsafe { GetCursorPos(&mut pt) };
    let flags = TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN;

    // SAFETY: menu valid; hwnd valid; flags are documented bits; prcRect=None.
    // With TPM_RETURNCMD the return value IS the menu-item ID (or 0 on
    // cancel / error).
    let id = unsafe { TrackPopupMenu(menu, flags, pt.x, pt.y, Some(0), hwnd, None) };
    // SAFETY: menu came from CreatePopupMenu; DestroyMenu owns it.
    let _ = unsafe { DestroyMenu(menu) };

    // Workaround for the documented "menu doesn't dismiss" issue: post a
    // WM_NULL (msg = 0) so the menu modal loop sees activity and exits.
    let _ = unsafe { PostMessageW(Some(hwnd), 0, WPARAM(0), LPARAM(0)) };

    match id.0 as usize {
        MENU_ID_PAUSE => send_action(TrayAction::TogglePause),
        MENU_ID_RELOAD => send_action(TrayAction::ReloadConfig),
        MENU_ID_OPEN_CONFIG => open_config(),
        MENU_ID_OPEN_LOG_DIR => {
            if let Some(dir) = LOG_DIR.lock().clone() {
                shell_open(dir.as_os_str(), None);
            }
        }
        MENU_ID_AUTOSTART => toggle_autostart(),
        MENU_ID_QUIT => send_action(TrayAction::Quit),
        0 => {} // dismissed without selection
        other => tracing::debug!(other, "tray: unknown menu id"),
    }
}

/// Whether "Start with Windows" is ticked: the `Run` entry exists, starts
/// this copy of DWMend, and isn't switched off in Task Manager or Settings.
fn starts_with_windows() -> bool {
    match crate::autostart::status() {
        Ok(entry) => entry.is_some_and(|e| e.starts_this_exe()),
        Err(e) => {
            tracing::warn!(error = %e, "tray: couldn't read the autostart entry");
            false
        }
    }
}

/// "Start with Windows" was clicked. An entry for another copy of DWMend,
/// or one switched off elsewhere, counts as off, so turning it on points it
/// at this copy and switches it back on.
fn toggle_autostart() {
    use crate::ui::toast::{ToastLevel, show};
    if starts_with_windows() {
        match crate::autostart::disable() {
            Ok(()) => {
                tracing::info!("autostart disabled from the tray");
                show(ToastLevel::Info, "DWMend won't start with Windows".into());
            }
            Err(e) => {
                tracing::warn!(error = %e, "tray: couldn't disable autostart");
                show(
                    ToastLevel::Error,
                    format!("Couldn't turn off Start with Windows: {e}"),
                );
            }
        }
    } else {
        match crate::autostart::enable() {
            Ok(path) => {
                tracing::info!(path = %path.display(), "autostart enabled from the tray");
                show(ToastLevel::Info, "DWMend will start with Windows".into());
            }
            Err(e) => {
                tracing::warn!(error = %e, "tray: couldn't enable autostart");
                show(
                    ToastLevel::Error,
                    format!("Couldn't turn on Start with Windows: {e}"),
                );
            }
        }
    }
}

fn send_action(action: TrayAction) {
    if let Some(tx) = EVENT_TX.get() {
        // try_send so a clogged channel can't stall the tray thread; menu
        // actions are user-initiated so dropping one is harmless (they'll
        // click again).
        let _ = tx.try_send(action);
    }
}

/// Open the config in its associated app, or in Notepad when `.toml` files
/// have none.
fn open_config() {
    let Some(path) = CONFIG_PATH.lock().clone() else {
        return;
    };
    if shell_open(path.as_os_str(), None) {
        return;
    }
    tracing::info!(path = %path.display(), "opening the config in Notepad");
    let quoted = format!("\"{}\"", path.display());
    if !shell_open(OsStr::new("notepad.exe"), Some(OsStr::new(&quoted))) {
        tracing::warn!(path = %path.display(), "couldn't open the config file");
    }
}

/// `ShellExecuteW` with the `open` verb. Returns false if it failed, e.g.
/// because no app is associated with the file's type.
fn shell_open(file: &OsStr, params: Option<&OsStr>) -> bool {
    let wide = |s: &OsStr| -> Vec<u16> { s.encode_wide().chain(std::iter::once(0)).collect() };
    let file = wide(file);
    let params = params.map(wide);
    // SAFETY: every PCWSTR is null or points to a NUL-terminated UTF-16
    // buffer that outlives the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file.as_ptr()),
            params
                .as_ref()
                .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW reports failure as a value of 32 or less.
    result.0 as isize > 32
}

fn utf16(bytes: &[u8]) -> Vec<u16> {
    bytes.iter().map(|&b| b as u16).collect()
}
