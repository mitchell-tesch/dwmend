//! Atomic batch window positioning via `BeginDeferWindowPos`.
//!
//! This is **the** smoothness primitive. Moving N windows individually with
//! `SetWindowPos` causes N separate composition frames and visible jitter
//! during a tile pass; deferring N moves into one HDWP makes them appear in
//! the same composition frame.
//!
//! Target rects are where each window's *visible frame* should go. Windows
//! 11 windows have an invisible resize border (about 7 px on the left,
//! right and bottom at 100 % scaling) outside that frame, which
//! `SetWindowPos` includes, so each target is grown by the window's own
//! border just before it's applied. That keeps gaps even and the focus
//! border centred around every window.
//!
//! Critical flags:
//! * `SWP_NOACTIVATE` — don't steal foreground when moving non-focused tiles
//! * `SWP_NOZORDER`   — keep current Z order; layout doesn't reshuffle stacks
//! * `SWP_NOREDRAW`   — don't trigger WM_PAINT during the defer (DWM redraws
//!   atomically when EndDeferWindowPos commits the batch)
//! * `SWP_FRAMECHANGED` — recompute non-client area; needed when geometry
//!   changes substantially or styles were edited.

use crate::Rect;
use crate::Result;
use crate::dwm;
use crate::rect::ToRect;
use color_eyre::eyre::eyre;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, GetWindowRect, HDWP, IsZoomed,
    SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOREDRAW, SWP_NOZORDER, SetWindowPos,
    ShowWindow,
};

/// Standard flag set used for every batched DWMend move.
pub const STD_FLAGS: u32 = SWP_NOACTIVATE.0 | SWP_NOZORDER.0 | SWP_NOREDRAW.0 | SWP_FRAMECHANGED.0;

/// Apply the entire set of (window, visible-frame rect) moves in a single
/// atomic pass. Returns `Ok(())` if all moves were queued successfully, or
/// `Err` if the OS failed to allocate the HDWP — in which case callers may
/// want to fall back to one-by-one `set_position`.
pub fn apply_positions(moves: &[(HWND, Rect)]) -> Result<()> {
    if moves.is_empty() {
        return Ok(());
    }

    // Pre-pass: synchronously restore any maximised windows. SetWindowPos is
    // silently ignored on a WS_MAXIMIZE window (it stores the new rect as
    // the "restored" rect but the visible rect stays full-screen), so
    // without this pre-pass the user's window stays expanded after toggling
    // monocle off or moving a manually-maximised window into a tile slot.
    // ShowWindow can briefly block on a hung app but that is the price for
    // guaranteed geometry on the next move.
    for &(hwnd, _) in moves {
        // SAFETY: IsZoomed is safe with any HWND.
        if unsafe { IsZoomed(hwnd) }.as_bool() {
            // SAFETY: ShowWindow is safe with any HWND; SW_RESTORE is a valid command.
            let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
        }
    }

    // SAFETY: nNumWindows >= 1 (we early-returned on empty).
    let mut hdwp: HDWP = unsafe { BeginDeferWindowPos(moves.len() as i32) }
        .map_err(|e| eyre!("BeginDeferWindowPos({}) failed: {e}", moves.len()))?;

    for &(hwnd, visible) in moves {
        // Measured after the restore above: a maximised window's border
        // sits off-screen and isn't the one it will have once moved.
        let r = window_rect_for(hwnd, visible);
        // SAFETY: hdwp valid (just allocated / re-returned); hwnd is opaque
        // OS handle, SetWindowPos-style flag set is valid.
        match unsafe {
            DeferWindowPos(
                hdwp,
                hwnd,
                None,
                r.x,
                r.y,
                r.w,
                r.h,
                windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(STD_FLAGS),
            )
        } {
            Ok(new) => hdwp = new,
            Err(e) => {
                // One failed move shouldn't abort the whole tile pass — log
                // and continue with the rest. If hdwp is now invalid, the
                // EndDeferWindowPos below will fail and we'll surface that.
                tracing::warn!(?hwnd, error = %e, "DeferWindowPos failed; continuing");
            }
        }
    }

    // SAFETY: hdwp valid; EndDeferWindowPos consumes it.
    unsafe {
        EndDeferWindowPos(hdwp).map_err(|e| eyre!("EndDeferWindowPos failed: {e}"))?;
    }
    Ok(())
}

/// One-off move for cases where `apply_positions` is overkill (drag-end
/// snap-to-tile, single floating-window placement, etc.). Uses the same flag
/// set, and the same visible-frame target, so behaviour matches the batch
/// path.
pub fn set_position(hwnd: HWND, visible: Rect) -> Result<()> {
    let r = window_rect_for(hwnd, visible);
    // SAFETY: SetWindowPos is safe with any HWND; insert-after = None.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            r.x,
            r.y,
            r.w,
            r.h,
            windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(STD_FLAGS),
        )
        .map_err(|e| eyre!("SetWindowPos failed: {e}"))
    }
}

/// The window rect that puts `hwnd`'s visible frame at `visible`.
fn window_rect_for(hwnd: HWND, visible: Rect) -> Rect {
    let mut window = RECT::default();
    // SAFETY: `window` is a valid out-param; a dead HWND just fails.
    if unsafe { GetWindowRect(hwnd, &mut window) }.is_err() {
        return visible;
    }
    match dwm::extended_frame_bounds(hwnd) {
        Ok(frame) => grow_by_invisible_border(visible, window.to_rect(), frame.to_rect()),
        Err(_) => visible,
    }
}

/// `visible` grown by the invisible border between a window's rect
/// (`window`) and its visible frame (`frame`). A border that doesn't look
/// like one (negative, or implausibly wide) is ignored.
fn grow_by_invisible_border(visible: Rect, window: Rect, frame: Rect) -> Rect {
    let border = [
        frame.left() - window.left(),
        frame.top() - window.top(),
        window.right() - frame.right(),
        window.bottom() - frame.bottom(),
    ];
    if border
        .iter()
        .any(|b| !(0..=MAX_INVISIBLE_BORDER).contains(b))
    {
        return visible;
    }
    let [left, top, right, bottom] = border;
    Rect::from_ltrb(
        visible.left() - left,
        visible.top() - top,
        visible.right() + right,
        visible.bottom() + bottom,
    )
}

/// Widest invisible border taken at face value (it's ~7 px at 100 %, ~14 px
/// at 200 % scaling).
const MAX_INVISIBLE_BORDER: i32 = 64;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_the_target_by_the_windows_invisible_border() {
        // A Windows 11 window at 100 %: 7 px on the left, right and bottom.
        let window = Rect::new(-6000, -6000, 800, 600);
        let frame = Rect::from_ltrb(-5993, -6000, -5207, -5407);
        let tile = Rect::new(8, 36, 1708, 1364);
        assert_eq!(
            grow_by_invisible_border(tile, window, frame),
            Rect::new(1, 36, 1722, 1371)
        );
    }

    #[test]
    fn a_window_without_a_border_goes_exactly_on_target() {
        let window = Rect::new(0, 0, 1920, 1080);
        let tile = Rect::new(8, 8, 948, 1064);
        assert_eq!(grow_by_invisible_border(tile, window, window), tile);
    }

    #[test]
    fn an_implausible_border_is_ignored() {
        // A minimised window's frame bounds aren't near its window rect.
        let window = Rect::new(-32000, -32000, 160, 28);
        let frame = Rect::new(0, 0, 1920, 1080);
        let tile = Rect::new(8, 8, 948, 1064);
        assert_eq!(grow_by_invisible_border(tile, window, frame), tile);
    }
}
