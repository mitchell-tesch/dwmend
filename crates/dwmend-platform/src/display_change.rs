//! Hidden top-level window that translates `WM_DISPLAYCHANGE` and
//! `WM_SETTINGCHANGE` into events on the main channel, so a monitor hot-plug
//! or DPI change triggers a re-enumerate, and a Windows theme change
//! (light/dark mode, accent colour, high contrast) a re-colour.
//!
//! Why a top-level window (and not a message-only HWND_MESSAGE window)?
//! Per Microsoft docs, `WM_DISPLAYCHANGE` is "only sent to top-level windows"
//! and message-only windows "do not receive broadcast messages" — that
//! includes `WM_SETTINGCHANGE` (SPI_SETWORKAREA). An HWND_MESSAGE-parented
//! listener silently swallows every monitor hot-plug, so the daemon never
//! re-tiles after an unplug and the apps stay sized for the dead monitor.
//!
//! To stay invisible without becoming message-only we create a 0×0 top-level
//! window with `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` and never set
//! `WS_VISIBLE`. Tool-window keeps it out of Alt-Tab and out of every
//! reasonable tiling WM's manage list (including our own `filter.rs`).
//!
//! Being DWMend's always-present hidden top-level window, it is also where
//! `WM_CLOSE` (an installer closing running copies) and `WM_ENDSESSION`
//! (sign-out, Restart Manager) become a [`crate::shutdown`] request.

use crate::Result;
use crate::shutdown::{self, ShutdownReason};
use color_eyre::eyre::eyre;
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DeregisterShellHookWindow, DestroyWindow, DispatchMessageW,
    GetMessageW, MSG, RegisterClassExW, RegisterShellHookWindow, RegisterWindowMessageW,
    SPI_SETHIGHCONTRAST, TranslateMessage, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_ENDSESSION, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE,
    WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayEvent {
    /// Display topology changed — count, resolution, or DPI moved.
    TopologyChanged,
    /// The Windows theme changed: light/dark mode, the accent colour or
    /// high contrast (see [`crate::theme`]).
    ThemeChanged,
    /// A window flashed for attention (`FlashWindowEx`); its handle.
    Flash(isize),
}

/// `HSHELL_FLASH`: `HSHELL_REDRAW | HSHELL_HIGHBIT`.
const HSHELL_FLASH: u32 = 0x8006;

/// The registered "SHELLHOOK" message; 0 until the listener registers it.
static SHELL_HOOK: AtomicU32 = AtomicU32::new(0);

static EVENT_TX: std::sync::OnceLock<Sender<DisplayEvent>> = std::sync::OnceLock::new();

/// Longest a sign-out or shutdown waits for DWMend's cleanup. It normally
/// takes milliseconds; Windows starts flagging apps that hold up sign-out
/// after about 5 s.
const SESSION_END_CLEANUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// `true` while the listener thread is running. Set on thread entry and
/// cleared by an RAII guard on exit (including panic). Polled by the
/// daemon's supervisor tick to detect silent thread death.
static LISTENER_ALIVE: AtomicBool = AtomicBool::new(false);

/// Spawn the listener thread. Returns a receiver of `DisplayEvent`s.
pub fn start() -> Result<Receiver<DisplayEvent>> {
    let (tx, rx) = unbounded();
    if EVENT_TX.set(tx).is_err() {
        return Err(eyre!("display_change::start called more than once"));
    }

    spawn_thread()?;
    Ok(rx)
}

/// Whether the listener thread is currently running. Used by the daemon's
/// supervisor to decide whether [`restart`] is needed.
pub fn is_alive() -> bool {
    LISTENER_ALIVE.load(Ordering::SeqCst)
}

/// Report a display change seen elsewhere, e.g. a DPI change on a monitor
/// this listener's own window isn't on, so the daemon re-reads monitors.
pub fn notify_changed() {
    if let Some(tx) = EVENT_TX.get() {
        let _ = tx.try_send(DisplayEvent::TopologyChanged);
    }
}

/// Respawn the listener thread on the existing channel. Intended for the
/// daemon's watchdog after observing [`is_alive`] return `false`.
pub fn restart() -> Result<()> {
    if EVENT_TX.get().is_none() {
        return Err(eyre!("display_change::restart called before start"));
    }
    if LISTENER_ALIVE.load(Ordering::SeqCst) {
        return Err(eyre!("display listener still alive; refusing to restart"));
    }
    spawn_thread()
}

fn spawn_thread() -> Result<()> {
    LISTENER_ALIVE.store(true, Ordering::SeqCst);
    std::thread::Builder::new()
        .name("dwmend-display".into())
        .spawn(run_thread)
        .map_err(|e| {
            LISTENER_ALIVE.store(false, Ordering::SeqCst);
            eyre!("failed to spawn dwmend-display thread: {e}")
        })?;
    Ok(())
}

fn run_thread() {
    // RAII guard: clears LISTENER_ALIVE on any exit path including panic.
    struct AliveGuard;
    impl Drop for AliveGuard {
        fn drop(&mut self) {
            LISTENER_ALIVE.store(false, Ordering::SeqCst);
        }
    }
    let _alive = AliveGuard;
    LISTENER_ALIVE.store(true, Ordering::SeqCst);

    let class_name = utf16(b"DwmendDisplayListener\0");

    // SAFETY: GetModuleHandleW(None) always returns the current EXE.
    let hinst = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => HINSTANCE(h.0),
        Err(e) => {
            tracing::error!(error = %e, "GetModuleHandleW failed; display listener disabled");
            return;
        }
    };

    let wnd_class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };

    // SAFETY: wnd_class fully initialized; class_name is a valid null-terminated wstr.
    let atom = unsafe { RegisterClassExW(&wnd_class) };
    if atom == 0 {
        tracing::error!("RegisterClassExW failed for display listener");
        return;
    }

    // Create a 0×0 hidden top-level window. We deliberately do NOT use
    // HWND_MESSAGE: WM_DISPLAYCHANGE and broadcast WM_SETTINGCHANGE skip
    // message-only windows entirely. WS_EX_TOOLWINDOW + WS_EX_NOACTIVATE
    // keep this helper out of Alt-Tab and out of our own manageability
    // filter (see `filter.rs`).
    // SAFETY: parameters are valid; PCWSTR pointers outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(class_name.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None, // hWndParent
            None, // hMenu
            Some(hinst),
            None,
        )
    };

    let hwnd = match hwnd {
        Ok(h) => h,
        Err(e) => {
            tracing::error!(error = %e, "CreateWindowExW failed for display listener");
            return;
        }
    };

    tracing::info!("display-change listener started");

    // Shell hook messages report windows flashing for attention, including
    // windows DWMend has hidden (whose taskbar buttons are gone).
    // SAFETY: the name is a static NUL-terminated literal; hwnd is ours.
    unsafe {
        SHELL_HOOK.store(RegisterWindowMessageW(w!("SHELLHOOK")), Ordering::SeqCst);
        if !RegisterShellHookWindow(hwnd).as_bool() {
            tracing::warn!("RegisterShellHookWindow failed; no attention highlights on the bar");
        }
    }

    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out-param. We pump the entire thread queue
        // (hwnd = None) rather than filtering to our hwnd, because broadcast
        // WM_SETTINGCHANGE arrives via SendNotifyMessage and may be posted
        // to the thread queue rather than addressed to a specific hwnd.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break;
        }
        // SAFETY: msg populated.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // SAFETY: destroy is safe with a valid hwnd; failure is just logged.
    unsafe {
        let _ = DeregisterShellHookWindow(hwnd);
        let _ = DestroyWindow(hwnd);
    }
    tracing::info!("display-change listener exited");
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        m if m != 0 && m == SHELL_HOOK.load(Ordering::SeqCst) => {
            if wparam.0 as u32 == HSHELL_FLASH
                && let Some(tx) = EVENT_TX.get()
            {
                let _ = tx.try_send(DisplayEvent::Flash(lparam.0));
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            if let Some(tx) = EVENT_TX.get() {
                let _ = tx.try_send(DisplayEvent::TopologyChanged);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // wparam == SPI_SETWORKAREA (0x002F) signals taskbar / dock changes.
            if wparam.0 as u32 == 0x002F
                && let Some(tx) = EVENT_TX.get()
            {
                let _ = tx.try_send(DisplayEvent::TopologyChanged);
            }
            // SAFETY: for WM_SETTINGCHANGE, lparam is null or a
            // null-terminated string naming the changed area.
            if (wparam.0 as u32 == SPI_SETHIGHCONTRAST.0
                || unsafe { is_settings_area(lparam, "ImmersiveColorSet") })
                && let Some(tx) = EVENT_TX.get()
            {
                let _ = tx.try_send(DisplayEvent::ThemeChanged);
            }
            LRESULT(0)
        }
        WM_SYSCOLORCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            if let Some(tx) = EVENT_TX.get() {
                let _ = tx.try_send(DisplayEvent::ThemeChanged);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // DefWindowProc would destroy only this helper window and silently
            // end display-change monitoring; shut the whole daemon down instead.
            shutdown::request(ShutdownReason::CloseRequested);
            LRESULT(0)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                shutdown::request(ShutdownReason::SessionEnding);
                // Windows may end the process as soon as this returns, so
                // give the daemon time to show its hidden windows again and
                // remove the crash-recovery snapshot.
                if !shutdown::wait_for_cleanup(SESSION_END_CLEANUP_TIMEOUT) {
                    tracing::warn!("session ending before DWMend finished cleaning up");
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        // SAFETY: DefWindowProcW is the documented fallback handler.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Whether a `WM_SETTINGCHANGE` lparam names `area` (case-insensitively).
///
/// # Safety
/// `lparam` must be null or point to a null-terminated UTF-16 string.
unsafe fn is_settings_area(lparam: LPARAM, area: &str) -> bool {
    if lparam.0 == 0 {
        return false;
    }
    // SAFETY: the caller guarantees a null-terminated string.
    let name = PCWSTR(lparam.0 as *const u16);
    let name = unsafe { name.as_wide() };
    String::from_utf16(name).is_ok_and(|s| s.eq_ignore_ascii_case(area))
}

/// Convert a byte literal ending in `\0` to a Vec<u16> null-terminated wstr.
fn utf16(bytes: &[u8]) -> Vec<u16> {
    bytes.iter().map(|&b| b as u16).collect()
}
