//! Global hotkeys via `RegisterHotKey`.
//!
//! ## Why not WH_KEYBOARD_LL
//!
//! A previous iteration used a low-level keyboard hook. The hook works, but
//! Windows enforces a strict `LowLevelHooksTimeout` (~300 ms). If the hook
//! thread's message pump is delayed even briefly — by file rotation in
//! `tracing-appender`, by lock contention, or by COM activation in another
//! subsystem — Windows quietly removes the hook *and* throttles input
//! system-wide for the duration of the timeout. That made the daemon look
//! "alive but unresponsive" with no clear failure mode in the log.
//!
//! `RegisterHotKey` avoids all of that:
//! * No global hook injected into other processes
//! * No callback budget; events arrive as ordinary `WM_HOTKEY` messages
//! * The OS resolves modifier state for us
//! * Built-in conflict detection (returns an Err if the combo is taken)
//!
//! Tradeoff: a few combos are reserved by the OS (`SUPER+L` = lock,
//! `SUPER+TAB` = task view, etc.). Those registrations fail and we log a
//! warning rather than aborting.
//!
//! ## Threading model
//!
//! One dedicated thread:
//!   1. Creates a message-only window
//!   2. Iterates the table and calls `RegisterHotKey` for each entry
//!   3. Pumps `GetMessage` and forwards `WM_HOTKEY` events to a channel
//!
//! [`restart`] swaps in a different table (config reload, pause / resume) by
//! stopping that thread, which releases its hotkeys, and starting a new one.

use crate::Result;
use color_eyre::eyre::eyre;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use std::collections::HashMap;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    MSG, PostThreadMessageW, RegisterClassExW, TranslateMessage, WINDOW_EX_STYLE, WM_DESTROY,
    WM_HOTKEY, WM_QUIT, WNDCLASSEXW, WS_OVERLAPPED,
};
use windows::core::PCWSTR;

bitflags::bitflags! {
    /// Modifier bitmask used as part of the hotkey lookup key.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct Mods: u8 {
        const SUPER = 0b0001;
        const CTRL  = 0b0010;
        const ALT   = 0b0100;
        const SHIFT = 0b1000;
    }
}

impl Mods {
    fn to_win32(self) -> HOT_KEY_MODIFIERS {
        // MOD_NOREPEAT: skip auto-repeat events while the key is held down.
        // Without this, holding `SUPER+H` for half a second would fire focus-left
        // a dozen times.
        let mut m = MOD_NOREPEAT;
        if self.contains(Mods::SUPER) {
            m |= MOD_WIN;
        }
        if self.contains(Mods::CTRL) {
            m |= MOD_CONTROL;
        }
        if self.contains(Mods::ALT) {
            m |= MOD_ALT;
        }
        if self.contains(Mods::SHIFT) {
            m |= MOD_SHIFT;
        }
        m
    }
}

/// A single binding entry: `((Mods, vk), HotkeyId)`. The `HotkeyId` is an
/// opaque integer the host crate maps back to a `Command`.
pub type HotkeyTable = HashMap<Combo, HotkeyId>;

/// A key combination: modifiers plus a virtual-key code.
pub type Combo = (Mods, u16);

/// Opaque integer identifying a binding. Owned and assigned by the consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HotkeyId(pub u32);

/// Message published when a registered hotkey fires.
#[derive(Debug, Clone, Copy)]
pub struct HotkeyMatch {
    pub id: HotkeyId,
    pub mods: Mods,
    pub vk: u16,
}

// ---- shared state ----------------------------------------------------------

static EVENT_TX: OnceLock<Sender<HotkeyMatch>> = OnceLock::new();

/// The current listener thread, if one has been started.
static LISTENER: Mutex<Option<Listener>> = Mutex::new(None);

struct Listener {
    handle: JoinHandle<()>,
    /// Win32 thread id, the target of `WM_QUIT`.
    tid: u32,
}

/// `true` while a listener thread is running. Cleared by an RAII guard in
/// the thread on any exit path including panic. Polled by the daemon's
/// supervisor tick to detect silent thread death.
static LISTENER_ALIVE: AtomicBool = AtomicBool::new(false);

/// How long to wait for a listener thread to register its hotkeys, or to
/// exit and release them.
const THREAD_TIMEOUT: Duration = Duration::from_millis(500);

/// When true, the host-side dispatcher should ignore non-toggle commands.
/// (We don't suppress the WM_HOTKEY itself; the host crate decides what to
/// act on. This flag exists as a coordination point with the rest of DWMend.)
pub static PAUSED: AtomicBool = AtomicBool::new(false);

// ---- public API -------------------------------------------------------------

/// Install all hotkeys in `table` on a dedicated thread.
///
/// Returns a `Receiver<HotkeyMatch>` for incoming events, plus the combos
/// that failed to register (taken by Windows or another app). The thread
/// owns the registrations for its lifetime; calling [`stop`] cleanly
/// unregisters them. May be called only once per process. If the thread
/// fails to come up, the error is logged and the daemon's supervisor
/// retries via [`restart`].
pub fn start(table: HotkeyTable) -> Result<(Receiver<HotkeyMatch>, Vec<Combo>)> {
    let (tx, rx) = unbounded();
    if EVENT_TX.set(tx).is_err() {
        return Err(eyre!("keyboard::start called more than once"));
    }
    let failed = spawn_listener(table).unwrap_or_else(|e| {
        tracing::error!(error = %e, "hotkey listener failed to start");
        Vec::new()
    });
    Ok((rx, failed))
}

/// Whether the listener thread is currently running. Used by the daemon's
/// supervisor to decide whether [`restart`] is needed.
pub fn is_alive() -> bool {
    LISTENER_ALIVE.load(Ordering::SeqCst)
}

/// Cooperative shutdown: ask the hotkey thread to exit, which unregisters
/// its hotkeys, without waiting for it.
pub fn stop() {
    if let Some(listener) = lock_listener().as_ref() {
        post_quit(listener.tid);
    }
}

/// Replace the registered hotkeys with `table`: stop the listener thread,
/// wait for it to release its hotkeys, then start a new one and wait for it
/// to register `table`. The channel returned by [`start`] carries on
/// unchanged. `RegisterHotKey` has no "swap registrations" API, so this is
/// how a config reload or a pause toggle changes the bindings.
///
/// Must be called only after [`start`]. Fails without starting a new thread
/// if the old one doesn't exit within 500 ms, in which case its bindings
/// stay active. On success, returns the combos that failed to register.
pub fn restart(table: HotkeyTable) -> Result<Vec<Combo>> {
    if EVENT_TX.get().is_none() {
        return Err(eyre!("keyboard::restart called before start"));
    }
    stop_listener()?;
    spawn_listener(table)
}

fn lock_listener() -> MutexGuard<'static, Option<Listener>> {
    LISTENER.lock().unwrap_or_else(PoisonError::into_inner)
}

fn post_quit(tid: u32) {
    // SAFETY: posting to a thread id is always safe; it fails harmlessly if
    // the thread has already exited.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
    }
}

/// Stop the listener thread and wait until it has exited, releasing its
/// hotkeys.
fn stop_listener() -> Result<()> {
    let mut slot = lock_listener();
    let Some(listener) = slot.take() else {
        return Ok(());
    };
    post_quit(listener.tid);
    let deadline = Instant::now() + THREAD_TIMEOUT;
    while !listener.handle.is_finished() {
        if Instant::now() >= deadline {
            // Keep tracking it so a later attempt can still stop it.
            *slot = Some(listener);
            return Err(eyre!(
                "hotkey listener did not exit within 500 ms; its bindings remain active"
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = listener.handle.join();
    Ok(())
}

/// Start a listener thread for `table` and wait until it has registered it.
/// Returns the combos that failed to register.
fn spawn_listener(table: HotkeyTable) -> Result<Vec<Combo>> {
    let (ready_tx, ready_rx) = bounded::<Vec<Combo>>(1);
    // Set before spawning so a supervisor tick can't mistake a listener
    // that is still starting for a dead one.
    LISTENER_ALIVE.store(true, Ordering::SeqCst);
    let handle = std::thread::Builder::new()
        .name("dwmend-hotkeys".into())
        .spawn(move || run_listener_thread(table, ready_tx))
        .map_err(|e| {
            LISTENER_ALIVE.store(false, Ordering::SeqCst);
            eyre!("failed to spawn dwmend-hotkeys thread: {e}")
        })?;
    // SAFETY: the join handle owns a valid thread handle.
    let tid = unsafe { GetThreadId(HANDLE(handle.as_raw_handle())) };
    let ready = ready_rx.recv_timeout(THREAD_TIMEOUT);
    // Tracked even if it failed to start, so the next restart joins it.
    *lock_listener() = Some(Listener { handle, tid });
    match ready {
        Ok(failed) => Ok(failed),
        Err(RecvTimeoutError::Disconnected) => {
            Err(eyre!("hotkey listener could not create its window"))
        }
        Err(RecvTimeoutError::Timeout) => Err(eyre!("hotkey listener did not start within 500 ms")),
    }
}

// ---- listener thread --------------------------------------------------------

fn run_listener_thread(table: HotkeyTable, ready: Sender<Vec<Combo>>) {
    // RAII guard: clears LISTENER_ALIVE on any exit path, including panics.
    // The supervisor in daemon.rs polls `is_alive()` and calls `restart()`
    // when this flips to false, so a clean teardown signal here is the
    // supervisor's only fault-detection input.
    struct AliveGuard;
    impl Drop for AliveGuard {
        fn drop(&mut self) {
            LISTENER_ALIVE.store(false, Ordering::SeqCst);
        }
    }
    let _alive = AliveGuard;

    let Some(hwnd) = create_message_window() else {
        tracing::error!("hotkey listener: could not create message window");
        return;
    };

    // Register each hotkey against this window. Windows uses an i32 ID space
    // 0..=0xBFFF for application-level hotkeys; we just monotonically allocate.
    // Map win_id -> (our_id, mods, vk) so WM_HOTKEY can be reverse-mapped.
    let mut index: HashMap<i32, (HotkeyId, Mods, u16)> = HashMap::with_capacity(table.len());
    let mut conflicts: Vec<Combo> = Vec::new();
    for (win_id, ((mods, vk), our_id)) in (1_i32..).zip(table.iter()) {
        let modifiers = mods.to_win32();
        // SAFETY: RegisterHotKey is safe with a valid hwnd; vk and modifiers
        // are simple integer parameters.
        match unsafe { RegisterHotKey(Some(hwnd), win_id, modifiers, *vk as u32) } {
            Ok(()) => {
                index.insert(win_id, (*our_id, *mods, *vk));
            }
            Err(e) => {
                tracing::warn!(
                    "hotkey {mods:?}+{vk:#x} failed to register (likely reserved by Windows \
                     or another app): {e}"
                );
                conflicts.push((*mods, *vk));
            }
        }
    }
    tracing::info!(
        registered = index.len(),
        failed = conflicts.len(),
        "hotkey listener started"
    );
    let _ = ready.send(conflicts);

    // Message pump. WM_HOTKEY arrives here for each registered combo. No
    // window filter: `WM_QUIT` is a thread message, which GetMessage only
    // returns when it isn't restricted to one window.
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a valid out-param.
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            // WM_QUIT (0) or error (-1).
            break;
        }
        if msg.message == WM_HOTKEY {
            let win_id = msg.wParam.0 as i32;
            if let Some(&(our_id, mods, vk)) = index.get(&win_id)
                && let Some(tx) = EVENT_TX.get()
            {
                let _ = tx.try_send(HotkeyMatch {
                    id: our_id,
                    mods,
                    vk,
                });
            }
            continue;
        }
        // SAFETY: msg is populated.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Cleanup.
    for &win_id in index.keys() {
        // SAFETY: hwnd valid; win_id was successfully registered above.
        let _ = unsafe { UnregisterHotKey(Some(hwnd), win_id) };
    }
    // SAFETY: hwnd valid.
    let _ = unsafe { DestroyWindow(hwnd) };
    tracing::info!("hotkey listener exited");
}

fn create_message_window() -> Option<HWND> {
    let class_name = utf16(b"DwmendHotkeyListener\0");

    // SAFETY: GetModuleHandleW(None) always returns the current EXE.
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
    // SAFETY: wnd_class is fully initialised; class_name is a null-terminated wstr.
    let atom = unsafe { RegisterClassExW(&wnd_class) };
    // The class outlives the thread that registered it, so every listener
    // after the first finds it already registered.
    // SAFETY: GetLastError has no preconditions.
    if atom == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
        tracing::error!("RegisterClassExW failed for hotkey listener");
        return None;
    }

    // SAFETY: parameters are valid; PCWSTR pointers outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(class_name.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None, // hMenu
            Some(hinst),
            None,
        )
    };
    match hwnd {
        Ok(h) => Some(h),
        Err(e) => {
            tracing::error!(error = %e, "CreateWindowExW failed for hotkey listener");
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
        WM_DESTROY => LRESULT(0),
        // SAFETY: DefWindowProcW is the documented fallback handler.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Convert a byte literal ending in `\0` to a Vec<u16> null-terminated wstr.
fn utf16(bytes: &[u8]) -> Vec<u16> {
    bytes.iter().map(|&b| b as u16).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_F24;

    // The only test that may call `start` (it works once per process). An
    // empty table registers no hotkeys, so it doesn't clash with a running
    // DWMend.
    #[test]
    fn restart_replaces_the_running_listener() {
        let (_rx, failed) = start(HotkeyTable::new()).expect("start");
        assert!(failed.is_empty());
        assert!(is_alive());
        // Twice: each restart must stop a listener and re-create its window.
        for _ in 0..2 {
            assert!(restart(HotkeyTable::new()).expect("restart").is_empty());
            assert!(is_alive());
        }

        // A combo that's already taken is reported back. Claim an obscure
        // one on this thread; if another app holds it, it fails all the same.
        let combo = (Mods::all(), VK_F24.0);
        // SAFETY: no window; the hotkey is tied to this thread.
        let claimed = unsafe { RegisterHotKey(None, 1, combo.0.to_win32(), combo.1 as u32) };
        let table = HotkeyTable::from([(combo, HotkeyId(1))]);
        assert_eq!(restart(table).expect("restart"), vec![combo]);
        if claimed.is_ok() {
            // SAFETY: registered above on this thread.
            let _ = unsafe { UnregisterHotKey(None, 1) };
        }

        stop_listener().expect("stop");
        assert!(!is_alive());
    }
}
