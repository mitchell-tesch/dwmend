//! WinEvent → state mutation glue.

use crate::commands::{admit, recheck_rules_after_title_change};
use crate::config::Rule;
use crate::ids::WindowId;
use crate::state::WindowManager;
use crate::window::{HiddenEvent, ShownEvent, WindowMode, classify_hidden, classify_shown};
use dwmend_platform::window::Window;
use dwmend_platform::winevent::WinEvent;
use std::time::Instant;

/// Dispatch a single WinEvent against the WM state.
///
/// Returns `true` if the bar state may have changed (focus, focused title,
/// workspace contents, pause). The caller uses this to skip
/// `publish_bar_state` for noisy events like `LocationChanged` so the bar
/// thread isn't repainted hundreds of times per second during mouse drags
/// or animations. Snapshot equality in `bar::update` is the second line of
/// defense; this is the first.
pub fn handle(wm: &mut WindowManager, rules: &[Rule], event: WinEvent) -> bool {
    if let WinEvent::LocationChanged(_) = event {
        // Re-arm the hook before reading the window's rect, whatever happens
        // to this event, or no further location change would get through.
        dwmend_platform::winevent::location_handled();
    }
    // A foreground change can be overtaken before DWMend reads it: hiding
    // the focused window makes Windows activate another one for a moment,
    // and DWMend then focuses the window it meant to. Following the stale
    // event would flick focus there and back; the current foreground
    // window has an event of its own coming.
    if let WinEvent::Foreground(h) = event
        && dwmend_platform::window::foreground() != Some(Window(h))
    {
        tracing::debug!(
            hwnd = format!("{h:#x}"),
            "ignoring a stale foreground change"
        );
        return false;
    }
    if wm.paused {
        // While paused, still track foreground (so re-focus works post-resume)
        // and full-screen windows (so the bar keeps out of their way), but
        // skip everything structural; resuming rescans the desktop.
        match event {
            WinEvent::Foreground(h) => {
                wm.set_foreground(WindowId(h));
                wm.check_fullscreen(WindowId(h));
                return true;
            }
            WinEvent::LocationChanged(_) => return wm.watched_window_moved(),
            _ => return false,
        }
    }

    match event {
        WinEvent::Shown(h) => {
            let id = WindowId(h);
            let Some(mw) = wm.windows.get_mut(&id) else {
                if admit(wm, rules, Window(h)) {
                    tracing::debug!(?h, "admitted new window");
                }
                return true;
            };
            let own_echo = mw.take_echo(true, Instant::now());
            match classify_shown(own_echo, mw.hidden_by_us, Window(h).is_visible()) {
                // Our own show arriving (whoever issued it already retiled),
                // or a show that has since been undone.
                ShownEvent::OwnShow | ShownEvent::Stale => false,
                ShownEvent::AppShow => {
                    // The app showed its window again (e.g. restored from the
                    // tray); put it back into the layout.
                    window_returned(wm, id);
                    true
                }
                ShownEvent::Activation => {
                    if let Err(e) = wm.activate_hidden_window(id) {
                        tracing::warn!(error = %e, "bringing a hidden window forward failed");
                    }
                    true
                }
            }
        }
        WinEvent::Destroyed(h) => {
            let _ = wm.unmanage(WindowId(h));
            true
        }
        WinEvent::Hidden(h) => {
            let id = WindowId(h);
            let Some(mw) = wm.windows.get_mut(&id) else {
                return false;
            };
            let own_echo = mw.take_echo(false, Instant::now());
            match classify_hidden(own_echo, mw.hidden_by_us, Window(h).is_visible()) {
                HiddenEvent::OwnHide | HiddenEvent::Stale => false,
                HiddenEvent::AppHide => {
                    // App hid its own window (typically tray-minimise via
                    // ShowWindow(SW_HIDE)). Soft-remove it from the layout so
                    // the slot doesn't sit blank.
                    let _ = wm.soft_remove(id);
                    true
                }
            }
        }
        WinEvent::Cloaked(h) => {
            let id = WindowId(h);
            if !wm.windows.contains_key(&id) {
                return false;
            }
            // The shell cloaks the windows of a virtual desktop the user
            // switched away from (or moved the window to). A tile keeps its
            // place for when it's back.
            if Window(h).is_cloaked_by_shell() && wm.window_left_desktop(id).unwrap_or(false) {
                return true;
            }
            // Another way to tray-minimise on modern Win11 (some apps cloak
            // via DWM rather than calling ShowWindow). Same handling as
            // Hidden: yield the slot + transfer focus.
            let _ = wm.soft_remove(id);
            true
        }
        WinEvent::Uncloaked(h) => {
            let id = WindowId(h);
            if wm.windows.contains_key(&id) {
                if wm.is_away(id) {
                    let _ = wm.window_back_on_desktop(id);
                    wm.check_fullscreen(id);
                } else {
                    let _ = wm.soft_restore(id);
                }
                return true;
            }
            // OS uncloaked a window we don't know about — it may now be
            // newly manageable (typical pattern after a Virtual Desktop
            // switch back to ours).
            let _ = admit(wm, rules, Window(h));
            true
        }
        WinEvent::Foreground(h) => {
            let id = WindowId(h);
            // A window that wasn't manageable when it appeared (e.g. it was
            // minimised when DWMend started) is picked up once it's focused.
            if !wm.windows.contains_key(&id) {
                admit(wm, rules, Window(h));
            }
            wm.set_foreground(id);
            // Catch a window that went full screen while DWMend wasn't
            // watching it, e.g. Alt+Tab back to a game.
            wm.check_fullscreen(id);
            true
        }
        WinEvent::MoveSizeStart(_) => {
            // The focus border follows the window through the drag via its
            // location changes; the end of the drag settles the layout.
            false
        }
        WinEvent::MoveSizeEnd(h) => {
            let id = WindowId(h);
            let Some(mode) = wm.windows.get(&id).map(|mw| mw.mode) else {
                return false;
            };
            let bar_changed = if mode == WindowMode::Floating {
                // Keep the floating window where the user dropped it.
                wm.floating_window_moved(id).unwrap_or(false)
            } else {
                // Swap with the tile it was dropped on, move a split, or
                // snap back into its tile.
                wm.tiled_window_dropped(id).unwrap_or(false)
            };
            wm.refresh_focus_border();
            bar_changed
        }
        WinEvent::Minimized(h) => {
            // Title-bar minimise. Same shape as tray-minimise — free the
            // BSP slot, transfer focus to a sibling.
            let id = WindowId(h);
            if wm.windows.contains_key(&id) {
                let _ = wm.soft_remove(id);
                return true;
            }
            false
        }
        WinEvent::Restored(h) => {
            // Window came back from minimise (e.g. clicked on the taskbar).
            let id = WindowId(h);
            if wm.windows.contains_key(&id) {
                window_returned(wm, id);
                return true;
            }
            // Minimised windows aren't managed, so one that was minimised
            // when DWMend started joins the layout when it's restored. (If
            // it still reads as minimised here, the Foreground event that
            // follows the restore admits it.)
            admit(wm, rules, Window(h))
        }
        WinEvent::LocationChanged(_) => {
            // Only watched windows' location changes reach here (see
            // `WindowManager::watched_windows`): the focused one was
            // maximised, snapped, dragged or resized itself, or one went
            // in or out of full screen. A full-screen change can alter
            // what subscribers see.
            wm.watched_window_moved()
        }
        WinEvent::NameChanged(h) => {
            // Refresh the cached title so logging and IPC stay accurate. The
            // bar only displays the *focused* window's title, so a
            // non-focused title change does not need a repaint.
            let id = WindowId(h);
            let is_focused = wm.focused_window == Some(id);
            if let Some(mw) = wm.windows.get_mut(&id)
                && let Ok(t) = Window(h).title()
            {
                mw.title = t;
            }
            recheck_rules_after_title_change(wm, rules, id) || is_focused
        }
    }
}

/// A managed window the app made visible again (restored from the taskbar or
/// tray) rejoins its workspace's layout. If that workspace isn't on screen,
/// the window is now showing over another one, so handle it like any hidden
/// window being brought forward.
fn window_returned(wm: &mut WindowManager, id: WindowId) {
    let _ = wm.soft_restore(id);
    wm.check_fullscreen(id);
    let on_screen = wm
        .workspace_of_window(id)
        .and_then(|ws_id| wm.workspaces.get(&ws_id))
        .is_some_and(|ws| ws.is_visible());
    if !on_screen && let Err(e) = wm.activate_hidden_window(id) {
        tracing::warn!(error = %e, "bringing a returning window forward failed");
    }
}
