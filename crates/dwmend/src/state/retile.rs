//! Layout application: compute target rects from the BSP tree and apply
//! them in a single `BeginDeferWindowPos` batch. Also the shutdown helper
//! that un-hides every window DWMend hid.

use super::WindowManager;
use crate::ids::{WindowId, WorkspaceId};
use crate::window::Fullscreen;
use color_eyre::Result;
use dwmend_platform::defer_pos;
use dwmend_platform::{HWND, Rect};

impl WindowManager {
    /// The area a monitor's tiles go in: its work area (which the shell
    /// already shrinks for the bar, an app bar) minus the outer gaps, and
    /// minus the bar's height only if it couldn't register as an app bar.
    pub(super) fn monitor_layout_area(&self, m: &crate::monitor::Monitor) -> Rect {
        m.work_area_with_gap(
            self.gaps.top + crate::ui::bar::layout_reserve(&m.id.0),
            self.gaps.right,
            self.gaps.bottom,
            self.gaps.left,
        )
    }

    pub(super) fn workspace_work_area(&self, ws_id: WorkspaceId) -> Option<Rect> {
        let ws = self.workspaces.get(&ws_id)?;
        let mid = ws.active_monitor.as_ref()?;
        let m = self.monitors.get(mid)?;
        Some(self.monitor_layout_area(m))
    }

    /// Recompute every position for `ws_id` and apply them in a single
    /// `BeginDeferWindowPos` batch. A no-op while paused: DWMend leaves
    /// window geometry alone, and resuming retiles everything.
    pub fn retile_workspace(&mut self, ws_id: WorkspaceId) -> Result<()> {
        if self.paused {
            return Ok(());
        }
        // Only visible workspaces have geometry to apply.
        let Some(work_area) = self.workspace_work_area(ws_id) else {
            tracing::debug!(workspace = ws_id.0, "retile skipped: workspace not visible");
            return Ok(());
        };

        // Compute everything we need while the workspace borrow is alive,
        // then drop it so we can mutate `self.windows` for visibility flips
        // without conflicting borrows.
        struct RetilePlan {
            moves: Vec<(HWND, Rect)>,
            visible_ids: Vec<WindowId>,
            hidden_in_stacks: Vec<WindowId>,
        }

        let plan: RetilePlan = {
            let Some(ws) = self.workspaces.get(&ws_id) else {
                return Ok(());
            };
            // Full-screen windows keep their slot but aren't moved into it:
            // an app's full-screen window keeps the geometry the app gave
            // it, and a toggled one's visible frame covers its whole monitor.
            // (Every rect here is a visible frame; see `defer_pos`.)
            let monitor_bounds = ws
                .active_monitor
                .as_ref()
                .and_then(|mid| self.monitors.get(mid))
                .map(|m| m.info.bounds);
            let place = |id: WindowId, rect: Rect| -> Option<(HWND, Rect)> {
                let hwnd = dwmend_platform::window::Window(id.0).hwnd();
                match self.windows.get(&id).map(|mw| mw.fullscreen) {
                    Some(Fullscreen::App) => None,
                    Some(Fullscreen::Toggled) => monitor_bounds.map(|b| (hwnd, b)),
                    _ => Some((hwnd, rect)),
                }
            };
            let (mut moves, mut visible_ids, hidden_in_stacks) = if ws.monocle {
                // Monocle mode: every tiled window gets the full area, inset
                // by the gap like a lone tile. The focused window's Z-order
                // keeps it visually on top; we do not currently hide
                // non-focused monocle members.
                let tiled = ws.tree.windows();
                let area = work_area.inset(self.gaps.inner.max(0));
                let moves: Vec<(HWND, Rect)> =
                    tiled.iter().filter_map(|id| place(*id, area)).collect();
                (moves, tiled, Vec::new())
            } else {
                let positions = ws.tree.compute(work_area, self.gaps.inner);
                let moves: Vec<(HWND, Rect)> = positions
                    .iter()
                    .filter_map(|(id, r)| place(*id, *r))
                    .collect();
                let visible_ids: Vec<WindowId> = positions.iter().map(|(id, _)| *id).collect();
                (moves, visible_ids, ws.tree.hidden_in_stacks())
            };
            // Floating windows keep their own rect, in monocle too. Rects are
            // stored as absolute pixel coordinates and can therefore point at
            // the *previous* monitor after a topology change (e.g. unplug +
            // promote-orphan). Clamp each one into the current work area so a
            // re-homed window stays visible instead of stretching off-screen.
            for (id, rect) in &ws.floating {
                moves.extend(place(*id, rect.clamp_inside(work_area)));
                visible_ids.push(*id);
            }
            RetilePlan {
                moves,
                visible_ids,
                hidden_in_stacks,
            }
        };

        // Step 1: un-hide any window that should be visible (e.g. a stack
        // member that just got cycled into focus).
        for id in &plan.visible_ids {
            self.show_managed(*id);
        }

        tracing::debug!(
            workspace = ws_id.0,
            work_area = ?work_area,
            window_count = plan.moves.len(),
            hidden_stack = plan.hidden_in_stacks.len(),
            "retiling workspace"
        );
        for (hwnd, rect) in &plan.moves {
            tracing::trace!(hwnd = %format!("{:#x}", hwnd.0 as isize), ?rect, "target rect");
        }

        // Step 2: batch-apply geometry.
        defer_pos::apply_positions(&plan.moves)?;

        // Step 3: hide non-focused stack members. `hide_managed` records the
        // hide so the WinEvent listener doesn't mistake it for the app
        // minimising to the tray.
        for id in &plan.hidden_in_stacks {
            self.hide_managed(*id);
        }

        // Refresh the focus overlay so the thick border follows the new
        // geometry (or stays hidden for a full-screen window).
        if let Some(focused) = self.focused_window
            && self
                .windows
                .get(&focused)
                .is_some_and(|mw| mw.workspace == ws_id)
        {
            self.show_border_around(focused);
        }
        Ok(())
    }

    pub fn retile_all(&mut self) -> Result<()> {
        for ws_id in self.workspaces.keys().copied().collect::<Vec<_>>() {
            let _ = self.retile_workspace(ws_id);
        }
        Ok(())
    }

    /// Apply `mode` to every workspace's BSP tree. Used at startup and on
    /// config reload so the configured layout takes effect everywhere.
    /// Runtime per-workspace toggles via [`Self::toggle_layout_mode`]
    /// will be reset by the next reload — same semantics i3 / Hyprland
    /// expose for their layout flags.
    pub fn apply_layout_mode_all(&mut self, mode: dwmend_layout::bsp::LayoutMode) {
        for ws in self.workspaces.values_mut() {
            ws.tree.set_layout_mode(mode);
        }
    }

    /// Restore visibility of every window DWMend ever hid. Called from the
    /// ctrl-c / quit path and from `dwmend.exe restore`.
    pub fn restore_all_managed_windows(&mut self) {
        // Hide the focus overlay so it doesn't survive the daemon.
        dwmend_platform::focus_border::hide();
        let hidden: Vec<WindowId> = self
            .windows
            .values()
            .filter(|mw| mw.hidden_by_us)
            .map(|mw| mw.id)
            .collect();
        for id in hidden {
            self.show_managed(id);
        }
    }

    /// Ids of every window DWMend is currently keeping hidden, sorted. This
    /// is what the crash-recovery snapshot records: the windows someone has
    /// to un-hide if DWMend dies.
    pub fn hidden_window_ids(&self) -> Vec<isize> {
        let mut ids: Vec<isize> = self
            .windows
            .values()
            .filter(|mw| mw.hidden_by_us)
            .map(|mw| mw.id.0)
            .collect();
        ids.sort_unstable();
        ids
    }
}
