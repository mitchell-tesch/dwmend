//! Process-wide DPI awareness.
//!
//! Must be called once at the very start of `main`, before *any* HWND is
//! created or queried. Per-Monitor v2 means the OS will NOT virtualise
//! coordinates for us — every monitor reports its own DPI and we are
//! responsible for using it. That's exactly what we want for a tiler that
//! spans mixed-DPI displays.
//!
//! ## Idempotency
//!
//! Our embedded manifest already sets PerMonitorV2 at process load time,
//! so this runtime call is technically redundant — but it's a useful guard
//! against builds that lose the manifest (e.g. a test harness, a future
//! `--no-manifest` flag, or any tool that re-links our object files).
//!
//! Windows refuses to **change** process DPI awareness once set, returning
//! `E_ACCESSDENIED`. We treat that as success: it means the manifest beat
//! us to the punch with the right value.

use crate::Result;
use color_eyre::eyre::eyre;
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    GetThreadDpiAwarenessContext, SetProcessDpiAwarenessContext,
};

/// Enable PerMonitorV2 awareness for this process if not already set.
///
/// Returns `Ok(())` even if the awareness was already set (by manifest or a
/// prior call). Returns `Err` only on truly unexpected failures.
pub fn set_per_monitor_v2() -> Result<()> {
    // SAFETY: GetThreadDpiAwarenessContext is a thread-safe Win32 call with
    // no parameters. The returned handle is a sentinel pointer, not heap.
    let current = unsafe { GetThreadDpiAwarenessContext() };
    // AreDpiAwarenessContextsEqual normalises the sentinel forms — never use
    // raw == here, the OS may hand back a value-equivalent but bit-different
    // pointer (especially when the awareness was set via manifest).
    // SAFETY: both arguments are valid Win32 DPI awareness contexts.
    let already_v2 = unsafe {
        AreDpiAwarenessContextsEqual(current, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool()
    };
    if already_v2 {
        tracing::info!("DPI awareness already PerMonitorV2 (manifest); skipping");
        return Ok(());
    }

    // SAFETY: SetProcessDpiAwarenessContext is a thread-safe Win32 call.
    match unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == windows::Win32::Foundation::E_ACCESSDENIED => {
            tracing::warn!(
                "DPI awareness was preset to a non-PerMonitorV2 value; \
                 layout math may be off on mixed-DPI setups"
            );
            Ok(())
        }
        Err(e) => Err(eyre!("SetProcessDpiAwarenessContext failed: {e}")),
    }
}

/// The DPI of 100 % scaling.
pub const BASE_DPI: u32 = 96;

/// `px` (a size at 100 % scaling) in physical pixels at `dpi`, rounded to
/// the nearest pixel. Every size in the config, and DWMend's own UI
/// metrics, go through this for the monitor they're shown on.
pub fn scale(px: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { BASE_DPI } else { dpi };
    let scaled = i64::from(px) * i64::from(dpi);
    let half = i64::from(BASE_DPI / 2) * scaled.signum();
    ((scaled + half) / i64::from(BASE_DPI)) as i32
}

/// The DPI of the monitor `hwnd` is on (96 if it can't be read).
pub fn for_window(hwnd: windows::Win32::Foundation::HWND) -> u32 {
    // SAFETY: GetDpiForWindow accepts any HWND and returns 0 on failure.
    match unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) } {
        0 => BASE_DPI,
        dpi => dpi,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_to_the_nearest_pixel() {
        assert_eq!(scale(8, 96), 8);
        assert_eq!(scale(8, 144), 12);
        assert_eq!(scale(28, 144), 42);
        assert_eq!(scale(3, 144), 5); // 4.5 rounds up
        assert_eq!(scale(320, 192), 640);
        assert_eq!(scale(7, 120), 9); // 125 %: 8.75
        assert_eq!(scale(-3, 144), -5);
        assert_eq!(scale(0, 144), 0);
    }

    #[test]
    fn an_unknown_dpi_means_100_percent() {
        assert_eq!(scale(28, 0), 28);
    }
}
