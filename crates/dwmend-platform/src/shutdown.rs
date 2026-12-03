//! Process-wide "please exit" signal for close requests that arrive as
//! window messages.
//!
//! DWMend has no main window. An installer closing running copies sends
//! `WM_CLOSE` to every top-level window of the process, and sign-out or
//! Restart Manager sends `WM_ENDSESSION`. The display-change listener's
//! hidden window turns those messages into a request on this channel, so the
//! daemon's event loop shuts down normally (un-hiding every window it hid)
//! instead of losing helper windows one at a time. DWMend's other top-level
//! windows simply ignore `WM_CLOSE`, which also stops Alt+F4 on the focus sink
//! from destroying it. Windows may end the process as soon as
//! `WM_ENDSESSION` has been handled, so that handler also waits for the
//! daemon to report its cleanup done.

use crossbeam_channel::{Receiver, Sender, unbounded};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// Why the process was asked to exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    /// Another process sent `WM_CLOSE`, for example the MSI installer before
    /// replacing `dwmend.exe`.
    CloseRequested,
    /// Windows is ending the session (sign-out, shutdown, or Restart Manager).
    SessionEnding,
}

type Channel = (Sender<ShutdownReason>, Receiver<ShutdownReason>);

static CHANNEL: OnceLock<Channel> = OnceLock::new();

fn channel() -> &'static Channel {
    CHANNEL.get_or_init(unbounded)
}

/// Receiver the daemon's event loop selects on.
pub fn receiver() -> Receiver<ShutdownReason> {
    channel().1.clone()
}

/// Ask the daemon to shut down. Safe to call from any thread, including
/// window procedures.
pub fn request(reason: ShutdownReason) {
    tracing::info!(?reason, "shutdown requested");
    let _ = channel().0.try_send(reason);
}

static CLEANED_UP: Mutex<bool> = Mutex::new(false);
static CLEANED_UP_CHANGED: Condvar = Condvar::new();

/// Called by the daemon once its shutdown cleanup is complete: hidden
/// windows shown again and the crash-recovery snapshot removed.
pub fn cleanup_finished() {
    *CLEANED_UP.lock().unwrap_or_else(PoisonError::into_inner) = true;
    CLEANED_UP_CHANGED.notify_all();
}

/// Block until the daemon reports [`cleanup_finished`], or `timeout`
/// passes. Returns whether the cleanup finished.
pub fn wait_for_cleanup(timeout: Duration) -> bool {
    let done = CLEANED_UP.lock().unwrap_or_else(PoisonError::into_inner);
    let (done, _) = CLEANED_UP_CHANGED
        .wait_timeout_while(done, timeout, |done| !*done)
        .unwrap_or_else(PoisonError::into_inner);
    *done
}
