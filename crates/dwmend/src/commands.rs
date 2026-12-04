//! High-level commands the WM accepts from hotkeys / IPC / config reload.
//!
//! `Command` is the wire-level enum; `dispatch` is the only thing
//! `main.rs` calls inside the mutex.

use crate::config::{Rule, RuleAction};
use crate::filter::{is_fixed_size, is_manageable, matching_action};
use crate::ids::{MonitorId, WindowId, WorkspaceId};
use crate::state::{NewWindow, WindowManager};
use crate::window::WindowMode;
use color_eyre::Result;
use dwmend_platform::Direction;
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum Command {
    // ---- intra-workspace -------
    FocusDirection(Direction),
    MoveDirection(Direction),
    Resize {
        dir: Direction,
        delta_px: i32,
    },
    ToggleFloat,
    ToggleMonocle,
    /// Make the focused window cover its monitor, or put it back.
    ToggleFullscreen,
    ToggleStack,
    /// Cycle the focused workspace through layout modes
    /// (Dwindle → Spiral → Dwindle…), re-arranging its tiles.
    ToggleLayoutMode,
    /// Flip the split holding the focused tile.
    ToggleSplit,
    /// Give every tile on the focused workspace the same area.
    Balance,
    StackSwallow(Direction),
    StackPop,
    FocusStackNext,
    FocusStackPrev,
    CloseFocused,

    // ---- workspaces ------------
    SwitchWorkspace(WorkspaceTarget),
    /// Switch the workspace shown on a SPECIFIC monitor (rather than the
    /// focused one). Used by bar-pill clicks and the mouse wheel over a
    /// bar: clicking pill 3 on monitor B should bring workspace 3 to
    /// monitor B even when the user's focus is currently on monitor A.
    SwitchWorkspaceOnMonitor(WorkspaceTarget, MonitorId),
    MoveFocusedToWorkspace(WorkspaceTarget),
    /// Move the focused window to a workspace without following it.
    SendFocusedToWorkspace(WorkspaceTarget),

    // ---- monitors --------------
    FocusMonitor(Direction),
    /// Move the focused window to the monitor in that direction.
    MoveToMonitor(Direction),

    // ---- daemon control --------
    TogglePause,
    ReloadConfig,
    /// Show a transient on-screen notification. Used by the IPC
    /// `notify <level> <text>` action. Levels: `info` / `warn` /
    /// `error`. The toast surfaces on the focused monitor; ignored
    /// silently when the toast subsystem is disabled or hasn't
    /// started.
    Notify(crate::ui::toast::ToastLevel, String),

    // ---- window peek -----------
    /// Open the window picker overlay (sticky mode) for the focused
    /// workspace or every workspace, or close it if it's already open.
    /// While the overlay is up, the existing `focus left/right/up/down`
    /// bindings move the highlight instead of moving WM focus.
    PeekToggle(PeekScope),
    /// Commit the current peek selection: focus the highlighted
    /// window and dismiss. No-op when peek isn't open.
    PeekConfirm,
    /// Close peek without picking (Esc while it's open).
    PeekDismiss,
    /// Move peek's highlight on its grid (the arrow keys while it's open).
    PeekNavigate(Direction),
    /// Move peek's highlight forward or back in reading order (Tab and
    /// Shift+Tab while it's open).
    PeekCycle(i32),

    Reap,
    Quit,

    // ---- internal --------------
    /// Sent by the file watcher when the config changes — handled by the host.
    ConfigChanged,
}

/// The workspace a workspace command is about, relative to a monitor (the
/// focused one, or the bar's for clicks and scrolling).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceTarget {
    Number(WorkspaceId),
    /// The next workspace with windows, in number order and wrapping
    /// round, that isn't shown on another monitor.
    Next,
    /// Like `Next`, going down.
    Prev,
    /// The workspace the monitor showed before its current one.
    BackAndForth,
}

/// Which windows peek shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeekScope {
    /// The focused workspace's.
    Workspace,
    /// Every workspace's, grouped by workspace.
    All,
}

impl Command {
    /// Commands that still run while DWMend is paused: the ones about DWMend
    /// itself rather than your windows.
    pub fn allowed_while_paused(&self) -> bool {
        matches!(
            self,
            Command::TogglePause
                | Command::Quit
                | Command::ReloadConfig
                | Command::ConfigChanged
                | Command::Notify(..)
        )
    }

    /// Whether holding the key down runs the command again at the
    /// keyboard's repeat rate, like holding an arrow key: stepping focus,
    /// moving or resizing. Anything else acts once per press.
    pub fn repeats_when_held(&self) -> bool {
        matches!(
            self,
            Command::FocusDirection(_)
                | Command::MoveDirection(_)
                | Command::Resize { .. }
                | Command::FocusStackNext
                | Command::FocusStackPrev
                | Command::PeekNavigate(_)
                | Command::PeekCycle(_)
        )
    }
}

/// Dispatch a command. The caller must hold the WM mutex.
pub fn dispatch(wm: &mut WindowManager, cmd: Command) -> Result<()> {
    use Command::*;

    // Auto-dismiss peek for any non-peek, non-focus-direction command
    // that arrives while the picker is open. Peek is a momentary
    // modal — pressing any other action implicitly closes it before
    // the action runs (so `Alt+1` while peeking still switches
    // workspace, the picker just gets out of the way first).
    //
    // FocusDirection is intercepted INSIDE `wm.focus_direction` to
    // move the highlight, so we don't dismiss for it here.
    let preserves_peek = matches!(
        cmd,
        FocusDirection(_) | PeekToggle(_) | PeekConfirm | PeekNavigate(_) | PeekCycle(_)
    );
    if !preserves_peek && crate::ui::peek::is_open() {
        crate::ui::peek::dismiss();
    }

    match cmd {
        FocusDirection(d) => wm.focus_direction(d),
        MoveDirection(d) => wm.move_focused_direction(d),
        Resize { dir, delta_px } => wm.resize_focused(dir, delta_px),
        ToggleFloat => wm.toggle_float(),
        ToggleMonocle => wm.toggle_monocle(),
        ToggleFullscreen => wm.toggle_fullscreen(),
        ToggleStack => wm.toggle_stack(),
        ToggleLayoutMode => wm.toggle_layout_mode(),
        ToggleSplit => wm.toggle_split(),
        Balance => wm.balance(),
        StackSwallow(d) => wm.stack_swallow(d),
        StackPop => wm.stack_pop(),
        FocusStackNext => wm.focus_stack_next(),
        FocusStackPrev => wm.focus_stack_prev(),
        CloseFocused => wm.close_focused(),

        SwitchWorkspace(t) => {
            let ws = wm.resolve_workspace(t, None)?;
            wm.switch_workspace(ws)
        }
        SwitchWorkspaceOnMonitor(t, mid) => {
            let ws = wm.resolve_workspace(t, Some(&mid))?;
            wm.switch_workspace_on_monitor(ws, mid)
        }
        MoveFocusedToWorkspace(t) => {
            let ws = wm.resolve_workspace(t, None)?;
            wm.move_focused_to_workspace(ws)
        }
        SendFocusedToWorkspace(t) => {
            let ws = wm.resolve_workspace(t, None)?;
            wm.send_focused_to_workspace(ws)
        }

        FocusMonitor(d) => wm.focus_monitor_direction(d),
        MoveToMonitor(d) => wm.move_focused_to_monitor(d),

        PeekToggle(scope) => wm.peek_toggle(scope),
        PeekConfirm => wm.peek_confirm(),
        PeekDismiss => {
            crate::ui::peek::dismiss();
            Ok(())
        }
        PeekNavigate(dir) => {
            crate::ui::peek::navigate(dir);
            Ok(())
        }
        PeekCycle(delta) => {
            crate::ui::peek::cycle(delta);
            Ok(())
        }

        TogglePause => {
            wm.paused = !wm.paused;
            dwmend_platform::keyboard::PAUSED
                .store(wm.paused, std::sync::atomic::Ordering::Relaxed);
            // Update the tray menu label so the next right-click reads
            // "Resume" instead of "Pause" (and vice versa).
            crate::ui::tray::set_paused(wm.paused);
            if wm.paused {
                // Resuming retiles everything, which shows it again.
                dwmend_platform::focus_border::hide();
            }
            tracing::info!(paused = wm.paused, "DWMend pause state changed");
            crate::ui::toast::show(
                crate::ui::toast::ToastLevel::Info,
                if wm.paused {
                    "Paused".to_string()
                } else {
                    "Resumed".to_string()
                },
            );
            Ok(())
        }
        Notify(level, text) => {
            // Routed via the command channel so external IPC clients
            // and bar-pill clicks share one entry point. The toast
            // subsystem itself decides the target monitor (the most
            // recently focused one published via `set_default_monitor`).
            crate::ui::toast::show(level, text);
            Ok(())
        }
        // ReloadConfig / Quit / Reap / ConfigChanged are handled in main.rs
        // because they need access to non-WM state (config file path,
        // hotkey table, listener handles).
        ReloadConfig | Quit | Reap | ConfigChanged => Ok(()),
    }
}

/// Apply the user's rules to a newly-created window. Returns true if it
/// should be managed (False = explicitly ignored).
pub fn admit(wm: &mut WindowManager, rules: &[Rule], win: dwmend_platform::window::Window) -> bool {
    if !is_manageable(win, rules) {
        return false;
    }
    let class = win.class().unwrap_or_default();
    let title = win.title().unwrap_or_default();
    let exe = win.exe_name();

    let id = WindowId(win.0);
    let action = matching_action(rules, &exe, &class, &title);

    // Workspace routing happens INSIDE `manage_routed` so the new window
    // is placed on the target workspace from the very first retile,
    // avoiding a brief flash on the focused workspace before being moved.
    // We still fall back to the default admit when the configured target
    // workspace doesn't exist (typo / out-of-range N) so the rule failure
    // doesn't drop the window.
    let routed = match action {
        Some(RuleAction::Workspace(n)) => {
            let target = WorkspaceId(n);
            if wm.workspaces.contains_key(&target) {
                Some(target)
            } else {
                tracing::warn!(
                    workspace = n,
                    exe = %exe,
                    class = %class,
                    "rule routes to nonexistent workspace; falling back to default placement"
                );
                None
            }
        }
        _ => None,
    };

    // `float` rules take effect as the window is inserted, so it keeps its
    // own size and the tiles around it never reflow. So does a window that
    // can't be resized (an installer, say), unless a rule says otherwise.
    let fixed_size = action.is_none() && is_fixed_size(win.style().0);
    if fixed_size {
        tracing::info!(hwnd = format!("{:#x}", win.0), exe = %exe, title = %title,
            "floating a window that can't be resized");
    }
    let new = NewWindow {
        id,
        title,
        class,
        exe_name: exe,
        mode: if action == Some(RuleAction::Float) || fixed_size {
            WindowMode::Floating
        } else {
            WindowMode::Tiled
        },
        rule_matched: action.is_some(),
    };
    let manage_result = match routed {
        Some(target) => wm.manage_routed(new, target),
        None => wm.manage(new),
    };
    manage_result.is_ok()
}

/// How long after a window appears a title change still re-runs the rules.
/// Some apps set their real title a moment after showing the window, which
/// would otherwise make title rules miss them; limiting it to this window
/// keeps an established window from jumping when, say, a browser tab's
/// title happens to match a rule.
const RULE_RECHECK_WINDOW: Duration = Duration::from_secs(3);

/// Re-run the rules for a recently admitted window whose title just changed.
/// Returns true if a rule matched and changed how the window is managed.
pub fn recheck_rules_after_title_change(
    wm: &mut WindowManager,
    rules: &[Rule],
    id: WindowId,
) -> bool {
    let Some(mw) = wm.windows.get_mut(&id) else {
        return false;
    };
    if mw.rule_matched || mw.admitted_at.elapsed() > RULE_RECHECK_WINDOW {
        return false;
    }
    let Some(action) = matching_action(rules, &mw.exe_name, &mw.class, &mw.title) else {
        return false;
    };
    mw.rule_matched = true;
    let current_ws = mw.workspace;
    tracing::info!(hwnd = format!("{:#x}", id.0), ?action, title = %mw.title,
        "rule matched after title change");
    let result = match action {
        RuleAction::Ignore => wm.unmanage(id),
        RuleAction::Float => wm.set_floating(id, true),
        // Undoes floating a window that can't be resized.
        RuleAction::Tile => wm.set_floating(id, false),
        RuleAction::Workspace(n) if WorkspaceId(n) != current_ws => {
            if wm.workspaces.contains_key(&WorkspaceId(n)) {
                wm.send_window_to_workspace(id, WorkspaceId(n))
            } else {
                Ok(())
            }
        }
        RuleAction::Workspace(_) | RuleAction::Manage => return false,
    };
    if let Err(e) = result {
        tracing::warn!(error = %e, "applying late rule match failed");
    }
    true
}

/// Bring DWMend's state back in line with the desktop after a pause, during
/// which window events were ignored: drop windows that closed, take
/// minimised, cloaked or app-hidden windows out of the layout (and put
/// returning ones back), keep floating windows where the user moved them,
/// deal with windows apps showed while DWMend was keeping them hidden, pick
/// up windows opened while paused, then retile. `wm.paused` must already be
/// false.
pub fn resync_after_pause(wm: &mut WindowManager, rules: &[Rule]) {
    // Every change below would retile; do it once per workspace at the end.
    wm.defer_retiles();
    // Echoes of shows/hides issued before the pause arrived while events
    // were being ignored.
    for mw in wm.windows.values_mut() {
        mw.pending_echoes.clear();
    }
    // The app window the user is in (a dialog's owner counts).
    let foreground_app = dwmend_platform::window::foreground().map(|w| WindowId(w.root_owner().0));
    let mut brought_forward = None;

    let ids: Vec<WindowId> = wm.windows.keys().copied().collect();
    for id in ids {
        let win = dwmend_platform::window::Window(id.0);
        if !win.is_alive() {
            let _ = wm.unmanage(id);
            continue;
        }
        let Some(hidden_by_us) = wm.windows.get(&id).map(|mw| mw.hidden_by_us) else {
            continue;
        };
        if hidden_by_us {
            // An app showed a window DWMend keeps hidden, e.g. a browser on
            // another workspace opening a link. Follow it if the user is in
            // it, as when not paused; otherwise put it away again.
            if win.is_visible() {
                if foreground_app == Some(id) {
                    brought_forward = Some(id);
                } else {
                    wm.force_hide(id);
                }
            }
            continue;
        }
        let in_layout = wm.is_in_layout(id);
        if wm.is_away(id) {
            // On another virtual desktop: it keeps its tile. One that came
            // back during the pause is reclaimed by the retile below.
            continue;
        }
        if win.is_minimized() || !win.is_visible() || win.is_cloaked() {
            // A tile moved to another virtual desktop keeps its place.
            if in_layout
                && !(win.is_cloaked_by_shell() && wm.window_left_desktop(id).unwrap_or(false))
            {
                let _ = wm.soft_remove(id);
            }
        } else if !in_layout {
            let _ = wm.soft_restore(id);
        }
    }
    wm.refresh_floating_rects();
    wm.recheck_fullscreen_all();
    match dwmend_platform::enumerate::enumerate_top_level() {
        Ok(all) => {
            for win in all {
                if !wm.windows.contains_key(&WindowId(win.0)) {
                    admit(wm, rules, win);
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "window scan after resume failed"),
    }
    // Windows may have been moved by hand while paused: every workspace.
    let _ = wm.retile_all();
    wm.retile_deferred();
    // After the retile, which shows the windows of the workspace it's on.
    if let Some(id) = brought_forward
        && let Err(e) = wm.activate_hidden_window(id)
    {
        tracing::warn!(error = %e, "bringing a hidden window forward after resume failed");
    }
}
