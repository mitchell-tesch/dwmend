//! Multi-monitor topology: directional monitor focus and the big
//! `reconcile_monitors` re-plug / unplug machine.

use super::WindowManager;
use crate::ids::{MonitorId, WindowId, WorkspaceId};
use crate::monitor::Monitor;
use crate::window::WindowMode;
use color_eyre::Result;
use dwmend_platform::monitor::MonitorInfo;
use dwmend_platform::{Direction, Rect};
use std::collections::HashMap;

/// Of `candidates`, the window nearest `from` going `dir`: centre distance,
/// with sideways distance counting double (like moving within a
/// workspace), so a window straight ahead wins.
fn nearest_window(from: Rect, dir: Direction, candidates: &[(WindowId, Rect)]) -> Option<WindowId> {
    let (sx, sy) = (from.center_x() as i64, from.center_y() as i64);
    candidates
        .iter()
        .min_by_key(|(_, r)| {
            let dx = r.center_x() as i64 - sx;
            let dy = r.center_y() as i64 - sy;
            let sideways = match dir {
                Direction::Left | Direction::Right => dy * dy,
                Direction::Up | Direction::Down => dx * dx,
            };
            dx * dx + dy * dy + 2 * sideways
        })
        .map(|(w, _)| *w)
}

impl WindowManager {
    /// The nearest monitor in `dir` from `from`, by centre.
    pub(super) fn monitor_in_direction(
        &self,
        from: &MonitorId,
        dir: Direction,
    ) -> Option<MonitorId> {
        let cur = self.monitors.get(from)?;
        let cur_center = (cur.info.bounds.center_x(), cur.info.bounds.center_y());

        let mut best: Option<(MonitorId, i64)> = None;
        for (mid, m) in &self.monitors {
            if mid == from {
                continue;
            }
            let (cx, cy) = (m.info.bounds.center_x(), m.info.bounds.center_y());
            let dx = (cx - cur_center.0) as i64;
            let dy = (cy - cur_center.1) as i64;
            let in_dir = match dir {
                Direction::Left => dx < 0,
                Direction::Right => dx > 0,
                Direction::Up => dy < 0,
                Direction::Down => dy > 0,
            };
            if !in_dir {
                continue;
            }
            let dist = dx * dx + dy * dy;
            if best.as_ref().map(|(_, b)| dist < *b).unwrap_or(true) {
                best = Some((mid.clone(), dist));
            }
        }
        best.map(|(mid, _)| mid)
    }

    pub fn focus_monitor_direction(&mut self, dir: Direction) -> Result<()> {
        let Some(cur_mid) = self.focused_monitor.clone() else {
            return Ok(());
        };
        if let Some(mid) = self.monitor_in_direction(&cur_mid, dir) {
            self.focused_monitor = Some(mid.clone());
            // Adopt the focused window of the new monitor's workspace. If
            // that workspace is empty, nothing is focused any more, as when
            // switching to an empty workspace: the window left on the other
            // monitor mustn't keep keyboard focus (or be what `close` hits).
            let target = self
                .monitors
                .get(&mid)
                .and_then(|m| self.workspaces.get(&m.current_workspace))
                .and_then(|ws| ws.tree.focused());
            self.apply_focus_borders(target);
            self.focused_window = target;
            if let Some(w) = target {
                let _ = dwmend_platform::window::Window(w.0).focus();
            }
        }
        Ok(())
    }

    /// Focus the window on the monitor in `dir` that's nearest the focused
    /// one, or just that monitor if its workspace is empty. Returns `false`
    /// if there's no monitor that way.
    pub(super) fn focus_across_monitors(&mut self, dir: Direction) -> bool {
        let Some(cur) = self.focused_monitor.clone() else {
            return false;
        };
        let Some(mid) = self.monitor_in_direction(&cur, dir) else {
            return false;
        };
        let Some(ws_id) = self.monitors.get(&mid).map(|m| m.current_workspace) else {
            return false;
        };
        let from = self.focus_origin(&cur);
        match nearest_window(from, dir, &self.window_rects(ws_id, true)) {
            Some(w) => self.focus_window(w),
            None => {
                self.focused_monitor = Some(mid);
                self.apply_focus_borders(None);
                self.focused_window = None;
            }
        }
        true
    }

    /// Move window `id` to the workspace on the monitor in `dir`, and focus
    /// it there. A tile lands beside the tile there nearest to it, on the
    /// side it came in from; a float keeps its place relative to the
    /// monitor. Returns `false` if there's no monitor that way.
    pub fn move_window_across_monitors(&mut self, id: WindowId, dir: Direction) -> Result<bool> {
        let Some(src) = self.workspace_of_window(id) else {
            return Ok(false);
        };
        let Some(src_mid) = self.monitor_of_workspace(src) else {
            return Ok(false);
        };
        let Some(mid) = self.monitor_in_direction(&src_mid, dir) else {
            return Ok(false);
        };
        let Some(dest) = self.monitors.get(&mid).map(|m| m.current_workspace) else {
            return Ok(false);
        };
        let Some(mode) = self.windows.get(&id).map(|mw| mw.mode) else {
            return Ok(false);
        };
        if dest == src {
            return Ok(false);
        }
        let from = dwmend_platform::window::Window(id.0)
            .visual_rect()
            .unwrap_or_default();
        let beside = nearest_window(from, dir, &self.window_rects(dest, false));

        let mut placed = false;
        let mut float_rect = None;
        if let Some(ws) = self.workspaces.get_mut(&src) {
            placed = ws.tree.remove(id);
            if let Some(pos) = ws.floating.iter().position(|(w, _)| *w == id) {
                float_rect = Some(ws.floating.remove(pos).1);
                placed = true;
            }
        }
        if let Some(mw) = self.windows.get_mut(&id) {
            mw.workspace = dest;
        }
        if placed {
            match mode {
                WindowMode::Tiled => {
                    let area = self.layout_area_for(dest);
                    if let Some(ws) = self.workspaces.get_mut(&dest) {
                        match beside {
                            Some(t) => ws.tree.insert_beside(id, t, dir.opposite(), area),
                            None => ws.tree.insert(id, area),
                        }
                    }
                }
                WindowMode::Floating => {
                    let (Some(a), Some(b)) = (self.monitors.get(&src_mid), self.monitors.get(&mid))
                    else {
                        return Ok(false);
                    };
                    let (dx, dy) = (
                        b.info.bounds.x - a.info.bounds.x,
                        b.info.bounds.y - a.info.bounds.y,
                    );
                    let r = float_rect.unwrap_or(from);
                    let rect = Rect::new(r.x + dx, r.y + dy, r.w, r.h);
                    let rect = match self.workspace_work_area(dest) {
                        Some(area) => rect.place_within(area),
                        None => rect,
                    };
                    if let Some(ws) = self.workspaces.get_mut(&dest) {
                        ws.floating.push((id, rect));
                    }
                }
            }
        }
        tracing::debug!(
            hwnd = format!("{:#x}", id.0),
            from = src.0,
            to = dest.0,
            ?dir,
            "moved a window across monitors"
        );
        // Focus first: the retile then puts the border round its new tile.
        self.focus_window(id);
        self.retile_workspace(src)?;
        self.retile_workspace(dest)?;
        Ok(true)
    }

    /// Move the focused window to the monitor in `dir`.
    pub fn move_focused_to_monitor(&mut self, dir: Direction) -> Result<()> {
        if let Some(id) = self.focused_window {
            self.move_window_across_monitors(id, dir)?;
        }
        Ok(())
    }

    /// Where focus is coming from: the focused window's frame, or the
    /// monitor itself when nothing's focused.
    fn focus_origin(&self, mid: &MonitorId) -> Rect {
        self.focused_window
            .and_then(|w| dwmend_platform::window::Window(w.0).visual_rect().ok())
            .or_else(|| self.monitors.get(mid).map(|m| m.info.bounds))
            .unwrap_or_default()
    }

    /// The windows on screen on `ws_id` and where they are: its tiles (just
    /// the focused one in monocle) and, if `floats`, its floating windows.
    fn window_rects(&self, ws_id: WorkspaceId, floats: bool) -> Vec<(WindowId, Rect)> {
        let (Some(ws), Some(area)) = (self.workspaces.get(&ws_id), self.workspace_work_area(ws_id))
        else {
            return Vec::new();
        };
        let mut out = if ws.monocle {
            ws.tree.focused().map(|w| (w, area)).into_iter().collect()
        } else {
            ws.tree.compute(area, self.inner_gap(ws_id))
        };
        if floats {
            out.extend(ws.floating.iter().copied());
        }
        out
    }
    ///
    /// ## Behaviour
    ///
    /// **Monitor unplugged.** The vanished monitor is removed from
    /// `self.monitors` and its workspace is *promoted* onto a surviving
    /// monitor so the user's windows stay visible. Whichever workspace
    /// was previously on that monitor goes to the pool, still accessible
    /// via `Alt+N`. Promotion targets the focused monitor first, then any
    /// surviving monitor in OS order; surplus orphans (more dead monitors
    /// than survivors) return to the pool with their windows hidden.
    ///
    /// **Monitor re-plugged.** New monitors prefer the workspace whose
    /// `last_seen_monitor` matches their stable id — i.e. the workspace
    /// that used to live there. This gives the "snap back" effect: unplug
    /// your second monitor, do work, plug it back in, and the windows
    /// return to where they were. If the matched workspace is currently
    /// visible on another (surviving) monitor it's swapped back; the
    /// workspace it displaces becomes the new monitor's previously-shown
    /// workspace or returns to the pool.
    ///
    /// **All monitors gone.** Laptop lid closed with no external display.
    /// All managed windows are hidden; the daemon stays alive and recovers
    /// when a monitor returns.
    ///
    /// **Side-effect:** also calls `bar::sync_monitors` so the per-monitor
    /// status bar HWNDs match the new topology — dead bars are destroyed
    /// (otherwise their stale snapshot lingers as a ghost on the surviving
    /// monitor), new bars are created.
    pub fn reconcile_monitors(&mut self, infos: Vec<MonitorInfo>) -> Result<()> {
        let mut by_id: HashMap<String, MonitorInfo> = infos
            .into_iter()
            .map(|i| (i.stable_id.clone(), i))
            .collect();

        // ---- 1. Detect dead monitors and the workspaces they were showing.
        let gone: Vec<MonitorId> = self
            .monitors
            .keys()
            .filter(|k| !by_id.contains_key(&k.0))
            .cloned()
            .collect();
        let orphaned_workspaces: Vec<WorkspaceId> = gone
            .iter()
            .filter_map(|mid| self.monitors.get(mid).map(|m| m.current_workspace))
            .collect();

        if !gone.is_empty() {
            tracing::info!(
                gone_monitors = gone.len(),
                orphan_workspaces = orphaned_workspaces.len(),
                "monitors removed from topology"
            );
        }

        // ---- 2. Detach dead monitors. We deliberately keep
        //         `last_seen_monitor` set on orphan workspaces so a future
        //         re-plug can route them back. NOTE: we do NOT hide orphan
        //         windows yet — if a surviving monitor can absorb them,
        //         retile is enough; we want to avoid a hide/show flash.
        for mid in &gone {
            self.monitors.remove(mid);
        }
        for ws_id in &orphaned_workspaces {
            if let Some(ws) = self.workspaces.get_mut(ws_id) {
                ws.active_monitor = None;
            }
        }

        // ---- 3. Repair focused_monitor if it died.
        if self
            .focused_monitor
            .as_ref()
            .is_none_or(|mid| !self.monitors.contains_key(mid))
        {
            self.focused_monitor = self
                .monitors
                .values()
                .find(|m| m.info.primary)
                .or_else(|| self.monitors.values().next())
                .map(|m| m.id.clone());
        }

        // ---- 4. Refresh info on surviving monitors (bounds/work_area/dpi).
        let mut to_retile: Vec<WorkspaceId> = Vec::new();
        for (mid, mon) in self.monitors.iter_mut() {
            if let Some(info) = by_id.remove(&mid.0) {
                mon.info = info;
                to_retile.push(mon.current_workspace);
            }
        }

        // ---- 5. Add brand-new monitors. For each, prefer the workspace
        //         whose `last_seen_monitor` matches (snap-back affinity);
        //         fall back to the first hidden workspace.
        let new_infos: Vec<MonitorInfo> = by_id.into_values().collect();
        for info in new_infos {
            let stable_id = info.stable_id.clone();
            let m = Monitor::new(info, WorkspaceId(1));

            // Affinity match: pick the workspace that lived on this monitor
            // before. Prefer one currently hidden (no swap needed); else
            // accept one currently visible on another monitor (we'll swap
            // it back below).
            let affinity_hidden = self
                .workspaces
                .iter()
                .find(|(_, ws)| {
                    !ws.is_visible() && ws.last_seen_monitor.as_deref() == Some(&stable_id)
                })
                .map(|(id, _)| *id);
            let affinity_visible = self
                .workspaces
                .iter()
                .find(|(_, ws)| {
                    ws.is_visible() && ws.last_seen_monitor.as_deref() == Some(&stable_id)
                })
                .map(|(id, _)| *id);

            // Pick: affinity_hidden > affinity_visible > first hidden > ws1.
            let (ws_id, needs_swap_from) = if let Some(id) = affinity_hidden {
                tracing::info!(
                    monitor = %stable_id, workspace = id.0,
                    "monitor returned; restoring its previous workspace from pool"
                );
                (id, None)
            } else if let Some(id) = affinity_visible {
                let current_mid = self.monitor_of_workspace(id);
                tracing::info!(
                    monitor = %stable_id, workspace = id.0,
                    "monitor returned; reclaiming workspace from another monitor"
                );
                (id, current_mid)
            } else {
                let pick = (1..=self.workspaces.len() as u32)
                    .find(|i| {
                        self.workspaces
                            .get(&WorkspaceId(*i))
                            .is_some_and(|ws| !ws.is_visible())
                    })
                    .map(WorkspaceId)
                    .unwrap_or(WorkspaceId(1));
                (pick, None)
            };

            // If we're stealing back a visible workspace, unbind it from
            // its current monitor first. The displaced monitor will then
            // need a replacement workspace; we leave that to the next pass
            // or to subsequent user action (it can `Alt+N` to whatever).
            if let Some(stolen_from) = needs_swap_from
                && let Some(ws) = self.workspaces.get_mut(&ws_id)
            {
                ws.active_monitor = None;
                // Pick a pool workspace for the stolen-from monitor so it
                // doesn't end up showing the same ws as us. Prefer one
                // whose last_seen_monitor matches it; else any hidden.
                let replacement = self
                    .workspaces
                    .iter()
                    .find(|(_, ws)| {
                        !ws.is_visible() && ws.last_seen_monitor.as_deref() == Some(&stolen_from.0)
                    })
                    .map(|(id, _)| *id)
                    .or_else(|| {
                        self.workspaces
                            .iter()
                            .find(|(id, ws)| !ws.is_visible() && **id != ws_id)
                            .map(|(id, _)| *id)
                    });
                if let Some(rep) = replacement {
                    self.bind_workspace_to_monitor(rep, &stolen_from);
                    if let Some(mon) = self.monitors.get_mut(&stolen_from) {
                        mon.current_workspace = rep;
                    }
                    to_retile.push(rep);
                }
            }

            // Bind the chosen workspace to this newly-arrived monitor and
            // unhide its windows.
            let ids: Vec<WindowId> = self
                .workspaces
                .get(&ws_id)
                .map(|ws| ws.all_windows())
                .unwrap_or_default();
            self.bind_workspace_to_monitor(ws_id, &m.id);
            for id in &ids {
                self.show_managed(*id);
            }
            let mut m = m;
            m.current_workspace = ws_id;
            m.noted_workspace = ws_id;
            self.monitors.insert(m.id.clone(), m);
            to_retile.push(ws_id);
        }

        if self.focused_monitor.is_none() {
            self.focused_monitor = self.monitors.keys().next().cloned();
        }

        // ---- 6. Re-home any orphans that weren't already adopted by
        //         affinity-matching in step 5. (A workspace gets adopted
        //         when its `last_seen_monitor` matches a returning monitor
        //         — typical unplug+replug.)
        let remaining_orphans: Vec<WorkspaceId> = orphaned_workspaces
            .iter()
            .copied()
            .filter(|ws_id| {
                self.workspaces
                    .get(ws_id)
                    .is_some_and(|ws| !ws.is_visible())
            })
            .collect();

        if !remaining_orphans.is_empty() {
            if self.monitors.is_empty() {
                tracing::warn!("no surviving monitors; hiding all orphan windows");
                for ws_id in &remaining_orphans {
                    let ids = self
                        .workspaces
                        .get(ws_id)
                        .map(|w| w.all_windows())
                        .unwrap_or_default();
                    self.record_before_hiding(&ids);
                    for id in &ids {
                        self.hide_managed(*id);
                    }
                }
            } else {
                let mut targets: Vec<MonitorId> = Vec::new();
                if let Some(mid) = self.focused_monitor.clone() {
                    targets.push(mid);
                }
                for mid in self.monitors.keys() {
                    if !targets.contains(mid) {
                        targets.push(mid.clone());
                    }
                }

                let pairs: Vec<(MonitorId, WorkspaceId)> = targets
                    .iter()
                    .cloned()
                    .zip(remaining_orphans.iter().copied())
                    .collect();
                for (target_mid, orphan_ws) in &pairs {
                    tracing::info!(
                        workspace = orphan_ws.0,
                        target_monitor = %target_mid,
                        "promoting orphaned workspace onto surviving monitor"
                    );
                    if let Err(e) = self.swap_workspace_onto_monitor(target_mid, *orphan_ws) {
                        tracing::warn!(
                            workspace = orphan_ws.0,
                            error = %e,
                            "failed to promote orphaned workspace"
                        );
                    }
                }

                for orphan_ws in remaining_orphans.iter().skip(targets.len()) {
                    tracing::info!(
                        workspace = orphan_ws.0,
                        "no monitor available; orphan workspace returned to pool"
                    );
                    let ids = self
                        .workspaces
                        .get(orphan_ws)
                        .map(|w| w.all_windows())
                        .unwrap_or_default();
                    self.record_before_hiding(&ids);
                    for id in &ids {
                        self.hide_managed(*id);
                    }
                }
            }
        }

        // ---- 7. Retile surviving + freshly-added workspaces. The
        //         promotion path in step 6 and the swap path in step 5
        //         already retile their targets, but a no-op retile is
        //         cheap and the de-duplication via HashSet is not worth
        //         the extra branching here.
        for ws in to_retile {
            let _ = self.retile_workspace(ws);
        }

        // ---- 8. Sync bar HWNDs to the new monitor set so stale dead-
        //         monitor bars stop drawing their last (now-incorrect)
        //         snapshot on top of the surviving monitor's bar.
        let specs: Vec<crate::ui::bar::BarSpec> = self
            .monitors
            .values()
            .map(|m| crate::ui::bar::BarSpec {
                monitor_id: m.id.0.clone(),
                bounds: m.info.bounds,
            })
            .collect();
        crate::ui::bar::sync_monitors(specs);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::ids::{MonitorId, WindowId, WorkspaceId};
    use crate::state::{AlreadyVisibleBehaviour, Gaps, WindowManager};
    use dwmend_platform::monitor::MonitorInfo;
    use dwmend_platform::{Direction, Rect};

    #[test]
    fn focusing_a_monitor_with_an_empty_workspace_clears_window_focus() {
        let monitor = |idx: i32| MonitorInfo {
            hmonitor: idx as isize,
            stable_id: format!("M{idx}"),
            friendly_name: String::new(),
            bounds: Rect::new(idx * 1920, 0, 1920, 1080),
            work_area: Rect::new(idx * 1920, 0, 1920, 1080),
            dpi: 96,
            primary: idx == 0,
        };
        let mut wm = WindowManager::new(
            vec![monitor(0), monitor(1)],
            2,
            Gaps::default(),
            AlreadyVisibleBehaviour::Swap,
        )
        .unwrap();
        let ws1 = wm.workspaces.get_mut(&WorkspaceId(1)).unwrap();
        ws1.tree.insert(WindowId(7), Rect::new(0, 0, 1920, 1080));
        wm.focused_window = Some(WindowId(7));

        wm.focus_monitor_direction(Direction::Right).unwrap();
        assert_eq!(wm.focused_monitor, Some(MonitorId("M1".into())));
        assert_eq!(wm.focused_window, None);
    }

    /// M0 (left) shows workspace 1 with tiled window 7; M1 (right) shows
    /// workspace 2 with tiles 8 and 9 side by side. 7 is focused.
    fn two_monitors() -> WindowManager {
        use crate::window::{Fullscreen, ManagedWindow, WindowMode};
        let monitor = |idx: i32| MonitorInfo {
            hmonitor: idx as isize,
            stable_id: format!("M{idx}"),
            friendly_name: String::new(),
            bounds: Rect::new(idx * 1920, 0, 1920, 1080),
            work_area: Rect::new(idx * 1920, 0, 1920, 1080),
            dpi: 96,
            primary: idx == 0,
        };
        let mut wm = WindowManager::new(
            vec![monitor(0), monitor(1)],
            2,
            Gaps::default(),
            AlreadyVisibleBehaviour::Swap,
        )
        .unwrap();
        for (id, ws) in [(7, 1), (8, 2), (9, 2)] {
            let id = WindowId(id);
            wm.windows.insert(
                id,
                ManagedWindow {
                    id,
                    workspace: WorkspaceId(ws),
                    mode: WindowMode::Tiled,
                    title: String::new(),
                    class: String::new(),
                    exe_name: String::new(),
                    hidden_by_us: false,
                    pending_echoes: Default::default(),
                    admitted_at: std::time::Instant::now(),
                    rule_matched: false,
                    fullscreen: Fullscreen::No,
                },
            );
            let area = wm.layout_area_for(WorkspaceId(ws));
            wm.workspaces
                .get_mut(&WorkspaceId(ws))
                .unwrap()
                .tree
                .insert(id, area);
        }
        wm.focused_window = Some(WindowId(7));
        wm
    }

    #[test]
    fn the_nearest_window_is_the_one_straight_ahead() {
        let from = Rect::new(0, 400, 100, 100);
        let candidates = [
            (WindowId(1), Rect::new(1000, 0, 100, 100)),
            (WindowId(2), Rect::new(1200, 400, 100, 100)),
            (WindowId(3), Rect::new(2000, 400, 100, 100)),
        ];
        // 1 is closer, but off to the side.
        assert_eq!(
            super::nearest_window(from, Direction::Right, &candidates),
            Some(WindowId(2))
        );
        assert_eq!(super::nearest_window(from, Direction::Right, &[]), None);
    }

    #[test]
    fn focus_carries_on_to_the_next_monitor_at_the_edge() {
        let mut wm = two_monitors();
        wm.focus_direction(Direction::Right).unwrap();
        assert_eq!(wm.focused_window, Some(WindowId(8)), "the nearer tile");
        assert_eq!(wm.focused_monitor, Some(MonitorId("M1".into())));
        // Within M1, then nothing beyond its right edge.
        wm.focus_direction(Direction::Right).unwrap();
        wm.focus_direction(Direction::Right).unwrap();
        assert_eq!(wm.focused_window, Some(WindowId(9)));
    }

    #[test]
    fn focus_onto_an_empty_monitor_clears_window_focus() {
        let mut wm = two_monitors();
        wm.workspaces
            .get_mut(&WorkspaceId(2))
            .unwrap()
            .tree
            .remove(WindowId(8));
        wm.workspaces
            .get_mut(&WorkspaceId(2))
            .unwrap()
            .tree
            .remove(WindowId(9));
        wm.focus_direction(Direction::Right).unwrap();
        assert_eq!(wm.focused_monitor, Some(MonitorId("M1".into())));
        assert_eq!(wm.focused_window, None);
    }

    #[test]
    fn a_stack_member_back_from_another_desktop_leaves_the_focused_one_shown() {
        let mut wm = two_monitors();
        let ws2 = wm.workspaces.get_mut(&WorkspaceId(2)).unwrap();
        ws2.tree.focus(WindowId(8));
        ws2.tree.toggle_stack_focused();
        // 8 was shown; it went to another desktop and the user moved on to 9.
        ws2.tree.set_away(WindowId(8), true);
        assert_eq!(ws2.tree.focused(), Some(WindowId(9)));
        wm.focused_window = Some(WindowId(9));

        // Retiling the fake windows fails, but the layout has changed by then.
        let _ = wm.window_back_on_desktop(WindowId(8));
        let tree = &wm.workspaces[&WorkspaceId(2)].tree;
        assert_eq!(tree.focused(), Some(WindowId(9)));
        assert_eq!(tree.hidden_in_stacks(), [WindowId(8)]);
    }

    #[test]
    fn move_carries_a_tile_onto_the_next_monitor_beside_the_nearest_tile() {
        let mut wm = two_monitors();
        // Moving the fake windows fails, but the layout has changed by then.
        let _ = wm.move_focused_direction(Direction::Right);
        assert_eq!(wm.windows[&WindowId(7)].workspace, WorkspaceId(2));
        assert!(wm.workspaces[&WorkspaceId(1)].tree.is_empty());
        let area = wm.layout_area_for(WorkspaceId(2));
        let tiles = wm.workspaces[&WorkspaceId(2)].tree.compute(area, 0);
        let x = |id| tiles.iter().find(|(w, _)| *w == WindowId(id)).unwrap().1.x;
        // 7 came in from the left, so it takes the left half of 8's tile.
        assert_eq!((x(7), x(8), x(9)), (1920, 2400, 2880));
        assert_eq!(wm.focused_window, Some(WindowId(7)));
        assert_eq!(wm.focused_monitor, Some(MonitorId("M1".into())));
    }
}
