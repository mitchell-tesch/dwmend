//! Process-level concerns shared by every subcommand: tracing init,
//! the panic-to-tracing bridge, and the per-session single-instance
//! guard for the daemon.

use crate::config;
use color_eyre::Result;
use color_eyre::eyre::eyre;
use std::path::Path;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{PCWSTR, w};

/// How many daily log files to keep, today's included.
const MAX_LOG_FILES: usize = 14;

/// Configure tracing: a daily-rolling file appender writing
/// `%LOCALAPPDATA%\dwmend\dwmend.<date>.log` and keeping the newest
/// [`MAX_LOG_FILES`], plus a colorised stderr layer for the console build
/// (`console_logs`). The returned guard must be kept alive for the duration
/// of the process so the non-blocking writer can drain on shutdown.
pub fn setup_tracing(console_logs: bool) -> Result<tracing_appender::non_blocking::WorkerGuard> {
    let dir = config::data_dir()?;
    std::fs::create_dir_all(&dir)?;
    rename_legacy_logs(&dir);
    let appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("dwmend")
        .filename_suffix("log")
        .max_log_files(MAX_LOG_FILES)
        .build(&dir)
        .map_err(|e| eyre!("open log file in {}: {e}", dir.display()))?;
    let (nb, guard) = tracing_appender::non_blocking(appender);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // Console layer — direct, unbuffered writes to stderr so the operator
    // sees every event in real time even if stdout is being piped.
    let console = console_logs.then(|| {
        tracing_subscriber::fmt::layer()
            .with_ansi(true)
            .with_writer(std::io::stderr)
    });
    tracing_subscriber::registry()
        .with(filter)
        // File layer — non-blocking, may delay-flush briefly.
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(nb),
        )
        .with(console)
        .try_init()
        .map_err(|e| eyre!("tracing init: {e}"))?;
    Ok(guard)
}

/// Rename logs written by DWMend 0.2.1 and earlier (`dwmend.log.<date>`)
/// to the current `dwmend.<date>.log`, so they open on double-click and
/// count towards [`MAX_LOG_FILES`] instead of being kept forever.
fn rename_legacy_logs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(date) = name.to_str().and_then(|n| n.strip_prefix("dwmend.log.")) else {
            continue;
        };
        let target = dir.join(format!("dwmend.{date}.log"));
        if !target.exists() {
            let _ = std::fs::rename(entry.path(), target);
        }
    }
}

/// Attach to the console of the process that started us — the terminal a
/// subcommand was typed in — so the windowless `dwmend.exe` can print. Does
/// nothing when there is none (launched from Explorer or a hotkey tool).
pub fn attach_parent_console() {
    // SAFETY: AttachConsole has no memory-safety preconditions.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// Show a modal error message. Used when the windowless daemon can't start,
/// since it has no console to print to.
pub fn show_error_dialog(message: &str) {
    let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("DWMend"),
            MB_OK | MB_ICONERROR,
        );
    }
}

pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| match info.location() {
        Some(loc) => tracing::error!(
            file = loc.file(),
            line = loc.line(),
            column = loc.column(),
            "panic: {info}"
        ),
        None => tracing::error!("panic: {info}"),
    }));
}

/// RAII guard around the per-session named mutex used for the
/// single-instance check. Holding the mutex prevents another `dwmend.exe`
/// from starting; dropping the guard (process exit, daemon shutdown)
/// releases ownership so the next launch succeeds immediately.
///
/// `HANDLE` is `*mut c_void` which is not `Send`, but the daemon's main
/// thread is the only one that touches this guard, so we explicitly mark
/// it `Send` to satisfy any future thread-bound storage. The OS does not
/// care which thread calls `CloseHandle`.
pub struct InstanceGuard(HANDLE);

// SAFETY: HANDLE is a kernel object reference; CloseHandle is documented
// thread-safe with respect to the handle being closed.
unsafe impl Send for InstanceGuard {}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: handle was returned by CreateMutexW above and has not been
        // closed elsewhere. The OS releases the named mutex when the last
        // process handle closes (or on process exit).
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Single-instance check using a per-session named mutex.
///
/// Compared to the previous `sysinfo`-based process-table scan, this is:
/// * **Atomic** — no race between "scan" and "begin running"; the OS
///   either gives us ownership or returns `ERROR_ALREADY_EXISTS`.
/// * **Fast** — a single Win32 call instead of loading every process's
///   metadata (which can take 100-300 ms on a busy box).
/// * **Self-cleaning** — the OS releases the mutex on process exit even
///   if we crash, so no stale lock file or PID file to clean up.
///
/// The `Local\` namespace prefix scopes the mutex to the current login
/// session, which is what we want: another user's dwmend running on the
/// same machine shouldn't block ours. The `-v1` suffix lets us bump the
/// name if a future change ever needs to invalidate the old lock.
pub fn ensure_single_instance() -> Result<InstanceGuard> {
    // SAFETY: lpmutexattributes None (default security descriptor),
    // binitialowner true (we own it on success), name is a static UTF-16
    // literal so the pointer is valid for the call.
    let handle = unsafe { CreateMutexW(None, true, w!("Local\\DwmendDaemon-mutex-v1")) };
    // Capture last error BEFORE any other Win32 call (eyre/tracing may run
    // code that resets it). `CreateMutexW` succeeds even when the named
    // object already exists — the distinguishing signal is GetLastError().
    let last_err = unsafe { GetLastError() };
    let handle = handle.map_err(|e| eyre!("CreateMutexW failed: {e}"))?;
    if last_err == ERROR_ALREADY_EXISTS {
        // SAFETY: handle came from CreateMutexW above; closing it does NOT
        // release the underlying named mutex (the other process still owns
        // it) — it just decrements our local reference count.
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Err(eyre!(
            "another dwmend.exe is already running — exit it before launching a new one"
        ));
    }
    Ok(InstanceGuard(handle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_logs_are_renamed_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("dwmend-log-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("dwmend.log.2026-12-01"), "old").unwrap();
        std::fs::write(dir.join("dwmend.log.2026-12-02"), "old").unwrap();
        std::fs::write(dir.join("dwmend.2026-12-02.log"), "new").unwrap();
        std::fs::write(dir.join("hwnds.json"), "[]").unwrap();

        rename_legacy_logs(&dir);

        assert!(dir.join("dwmend.2026-12-01.log").exists());
        assert!(!dir.join("dwmend.log.2026-12-01").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("dwmend.2026-12-02.log")).unwrap(),
            "new"
        );
        assert!(dir.join("dwmend.log.2026-12-02").exists());
        assert!(dir.join("hwnds.json").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
