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
    /// Gaps are sizes at 100 % scaling, scaled for the monitor.
    pub(super) fn monitor_layout_area(&self, m: &crate::monitor::Monitor) -> Rect {
        let px = |gap: i32| dwmend_platform::dpi::scale(gap, m.info.dpi);
        m.work_area_with_gap(
            px(self.gaps.top) + crate::ui::bar::layout_reserve(&m.id.0, m.info.dpi),
            px(self.gaps.right),
            px(self.gaps.bottom),
            px(self.gaps.left),
        )
    }

    /// The inner gap in physical pixels on `ws_id`'s monitor.
    pub(super) fn inner_gap(&self, ws_id: WorkspaceId) -> i32 {
        let dpi = self
            .monitor_of_workspace(ws_id)
            .and_then(|mid| self.monitors.get(&mid))
            .map_or(dwmend_platform::dpi::BASE_DPI, |m| m.info.dpi);
        dwmend_platform::dpi::scale(self.gaps.inner.max(0), dpi)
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
        if let Some(pending) = &mut self.deferred_retiles {
            pending.insert(ws_id);
            return Ok(());
        }
        // Only visible workspaces have geometry to apply.
        let Some(work_area) = self.workspace_work_area(ws_id) else {
            tracing::debug!(workspace = ws_id.0, "retile skipped: workspace not visible");
            return Ok(());
        };
        self.reclaim_returned_tiles(ws_id);

        // Compute everything we need while the workspace borrow is alive,
        // then drop it so we can mutate `self.windows` for visibility flips
        // without conflicting borrows.
        struct RetilePlan {
            moves: Vec<(HWND, Rect)>,
            visible_ids: Vec<WindowId>,
            hidden_in_stacks: Vec<WindowId>,
        }

        let gap = self.inner_gap(ws_id);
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
                let tiled = ws.tree.present_windows();
                let area = work_area.inset(gap);
                let moves: Vec<(HWND, Rect)> =
                    tiled.iter().filter_map(|id| place(*id, area)).collect();
                (moves, tiled, Vec::new())
            } else {
                let positions = ws.tree.compute(work_area, gap);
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
        self.record_before_hiding(&plan.hidden_in_stacks);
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

    /// Tiles away on another virtual desktop whose window is showing on
    /// this one again take their place back, even if the uncloak that said
    /// so is still queued. A desktop switch uncloaks its windows one event
    /// at a time, so this also lays them all out in the first retile.
    fn reclaim_returned_tiles(&mut self, ws_id: WorkspaceId) {
        let Some(ws) = self.workspaces.get(&ws_id) else {
            return;
        };
        let back: Vec<WindowId> = ws
            .tree
            .windows()
            .into_iter()
            .filter(|w| ws.tree.is_away(w))
            .filter(|w| !self.windows.get(w).is_some_and(|mw| mw.hidden_by_us))
            .filter(|w| !dwmend_platform::window::Window(w.0).is_cloaked_by_shell())
            .collect();
        if back.is_empty() {
            return;
        }
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            for w in back {
                ws.tree.set_away(w, false);
                tracing::debug!(hwnd = format!("{:#x}", w.0), "window back on this desktop");
            }
        }
        self.keep_tree_focus(ws_id);
    }

    /// Hold retiles back until [`Self::retile_deferred`], collecting which
    /// workspaces need one. A scan admitting N windows would otherwise
    /// retile after each, moving every window up to N times, and each move
    /// waits on the window's app.
    pub fn defer_retiles(&mut self) {
        self.deferred_retiles.get_or_insert_with(Default::default);
    }

    /// Stop deferring, and retile each workspace that asked for it once.
    pub fn retile_deferred(&mut self) {
        for ws_id in self.deferred_retiles.take().unwrap_or_default() {
            let _ = self.retile_workspace(ws_id);
        }
    }

    /// Apply `mode` to every workspace's BSP tree. Used at startup and on
    /// config reload so the configured layout takes effect everywhere.
    /// A workspace already in `mode` is left alone (so a reload doesn't undo
    /// `toggle_split`); others are re-arranged in it. Runtime toggles via
    /// [`Self::toggle_layout_mode`] are reset by the next reload — same
    /// semantics i3 / Hyprland expose for their layout flags.
    pub fn apply_layout_mode_all(&mut self, mode: dwmend_layout::bsp::LayoutMode) {
        let ids: Vec<WorkspaceId> = self.workspaces.keys().copied().collect();
        for ws_id in ids {
            let area = self.layout_area_for(ws_id);
            if let Some(ws) = self.workspaces.get_mut(&ws_id)
                && ws.tree.layout_mode() != mode
            {
                ws.tree.relayout(mode, area);
            }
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

#[cfg(test)]
mod tests {
    use crate::ids::WorkspaceId;
    use crate::state::{AlreadyVisibleBehaviour, Gaps, WindowManager};
    use dwmend_platform::Rect;
    use dwmend_platform::monitor::MonitorInfo;

    #[test]
    fn gaps_are_scaled_for_each_monitors_dpi() {
        let monitor = |idx: i32, dpi: u32| MonitorInfo {
            hmonitor: idx as isize,
            stable_id: format!("M{idx}"),
            friendly_name: String::new(),
            bounds: Rect::new(idx * 3000, 0, 3000, 2000),
            work_area: Rect::new(idx * 3000, 0, 3000, 1940),
            dpi,
            primary: idx == 0,
        };
        let gaps = Gaps {
            inner: 8,
            top: 4,
            right: 0,
            bottom: 2,
            left: 0,
        };
        let wm = WindowManager::new(
            vec![monitor(0, 96), monitor(1, 144)],
            2,
            gaps,
            AlreadyVisibleBehaviour::Swap,
        )
        .unwrap();
        assert_eq!(wm.inner_gap(WorkspaceId(1)), 8);
        assert_eq!(wm.inner_gap(WorkspaceId(2)), 12);
        assert_eq!(
            wm.workspace_work_area(WorkspaceId(1)),
            Some(Rect::new(0, 4, 3000, 1934))
        );
        assert_eq!(
            wm.workspace_work_area(WorkspaceId(2)),
            Some(Rect::new(3000, 6, 3000, 1931))
        );
    }

    #[test]
    fn deferred_retiles_run_once_per_workspace() {
        let monitor = MonitorInfo {
            hmonitor: 1,
            stable_id: "M1".into(),
            friendly_name: String::new(),
            bounds: Rect::new(0, 0, 1920, 1080),
            work_area: Rect::new(0, 0, 1920, 1040),
            dpi: 96,
            primary: true,
        };
        let mut wm = WindowManager::new(
            vec![monitor],
            3,
            Gaps::default(),
            AlreadyVisibleBehaviour::Swap,
        )
        .unwrap();
        wm.defer_retiles();
        for ws in [1, 2, 1, 1, 2] {
            wm.retile_workspace(WorkspaceId(ws)).unwrap();
        }
        // Deferring twice keeps what's already queued.
        wm.defer_retiles();
        assert_eq!(
            wm.deferred_retiles,
            Some([WorkspaceId(1), WorkspaceId(2)].into())
        );
        wm.retile_deferred();
        assert_eq!(wm.deferred_retiles, None);
        // Retiles run straight away again.
        wm.retile_workspace(WorkspaceId(1)).unwrap();
        assert_eq!(wm.deferred_retiles, None);
    }
}
