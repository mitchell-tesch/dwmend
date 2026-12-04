//! Workspace switching: bring a workspace to the focused monitor, swap
//! two visible workspaces between monitors, and move-and-follow a window
//! to another workspace.

use super::{AlreadyVisibleBehaviour, FALLBACK_FLOAT_RECT, WindowManager};
use crate::commands::WorkspaceTarget;
use crate::ids::{MonitorId, WindowId, WorkspaceId};
use crate::monitor::Monitor;
use crate::window::WindowMode;
use color_eyre::Result;
use color_eyre::eyre::eyre;
use std::collections::{BTreeMap, HashSet};

impl WindowManager {
    /// The workspace `target` means on `monitor` (the focused monitor if
    /// `None`). `next` and `prev` stay put when there's nowhere to go.
    pub fn resolve_workspace(
        &self,
        target: WorkspaceTarget,
        monitor: Option<&MonitorId>,
    ) -> Result<WorkspaceId> {
        if let WorkspaceTarget::Number(ws) = target {
            return Ok(ws);
        }
        let m = monitor
            .or(self.focused_monitor.as_ref())
            .and_then(|mid| self.monitors.get(mid))
            .ok_or_else(|| eyre!("no focused monitor"))?;
        match target {
            WorkspaceTarget::Number(ws) => Ok(ws),
            WorkspaceTarget::BackAndForth => m
                .previous_workspace
                .ok_or_else(|| eyre!("no previous workspace on this monitor")),
            WorkspaceTarget::Next => Ok(self.cycle_workspace(m, true)),
            WorkspaceTarget::Prev => Ok(self.cycle_workspace(m, false)),
        }
    }

    /// The nearest workspace after (or before) `m`'s, wrapping round, that
    /// has windows and isn't shown on another monitor.
    fn cycle_workspace(&self, m: &Monitor, forward: bool) -> WorkspaceId {
        let ids: Vec<WorkspaceId> = self.workspaces.keys().copied().collect();
        let Some(pos) = ids.iter().position(|id| *id == m.current_workspace) else {
            return m.current_workspace;
        };
        let occupied: HashSet<WorkspaceId> = self.windows.values().map(|mw| mw.workspace).collect();
        let n = ids.len();
        (1..n)
            .map(|step| {
                if forward {
                    ids[(pos + step) % n]
                } else {
                    ids[(pos + n - step) % n]
                }
            })
            .find(|id| {
                occupied.contains(id)
                    && self
                        .workspaces
                        .get(id)
                        .is_some_and(|ws| ws.active_monitor.as_ref().is_none_or(|a| *a == m.id))
            })
            .unwrap_or(m.current_workspace)
    }

    /// Record which workspace each monitor showed before its current one,
    /// for `back_and_forth`. Called once per main-loop iteration, so every
    /// way a monitor's workspace changes counts.
    pub fn note_workspaces(&mut self) {
        for m in self.monitors.values_mut() {
            if m.current_workspace != m.noted_workspace {
                m.previous_workspace = Some(m.noted_workspace);
                m.noted_workspace = m.current_workspace;
            }
        }
    }

    /// Apply `[general] workspace_names`: keys are workspace numbers. Keys
    /// that aren't are reported by `Config::problems`.
    pub fn set_workspace_names(&mut self, names: &BTreeMap<String, String>) {
        for ws in self.workspaces.values_mut() {
            ws.name = None;
        }
        for (key, name) in names {
            let name = name.trim();
            if let Ok(n) = key.trim().parse::<u32>()
                && !name.is_empty()
                && let Some(ws) = self.workspaces.get_mut(&WorkspaceId(n))
            {
                ws.name = Some(name.to_string());
            }
        }
    }

    /// Hyprland-style workspace command: bring `target` to the focused
    /// monitor. If `target` is already visible elsewhere, defer to
    /// `on_already_visible` (focus other monitor, or swap).
    pub fn switch_workspace(&mut self, target: WorkspaceId) -> Result<()> {
        if !self.workspaces.contains_key(&target) {
            return Err(eyre!("workspace {} does not exist", target.0));
        }
        let Some(focused_mid) = self.focused_monitor.clone() else {
            return Err(eyre!("no focused monitor"));
        };
        let Some(focused_mon) = self.monitors.get(&focused_mid) else {
            return Err(eyre!("focused monitor not found in state"));
        };
        if focused_mon.current_workspace == target {
            tracing::debug!(target = target.0, "switch_workspace: already current");
            return Ok(()); // no-op
        }

        // Where is `target` right now?
        let target_visible_on = self.monitor_of_workspace(target);
        tracing::debug!(
            target = target.0,
            focused_monitor = %focused_mid,
            target_visible_on = ?target_visible_on.as_ref().map(|m| &m.0),
            behaviour = ?self.on_already_visible,
            "switch_workspace"
        );

        match target_visible_on {
            Some(other_mid) if other_mid != focused_mid => {
                match self.on_already_visible {
                    AlreadyVisibleBehaviour::FocusOtherMonitor => {
                        self.focused_monitor = Some(other_mid);
                        // Focus the workspace's BSP-focused window.
                        let focused = self
                            .workspaces
                            .get(&target)
                            .and_then(|ws| ws.tree.focused());
                        if let Some(w) = focused {
                            self.apply_focus_borders(Some(w));
                            self.focused_window = Some(w);
                            let _ = dwmend_platform::window::Window(w.0).focus();
                        }
                        Ok(())
                    }
                    AlreadyVisibleBehaviour::Swap => {
                        self.swap_workspaces_between_monitors(focused_mid, other_mid, target)
                    }
                }
            }
            _ => {
                // target is hidden — bring it here, send our current to limbo.
                self.swap_workspace_onto_monitor(&focused_mid, target)
            }
        }
    }

    /// Bring `target` to a SPECIFIC monitor rather than the focused one.
    ///
    /// Used by bar-pill clicks: a click on monitor B's bar should bring
    /// the requested workspace to monitor B even if the user's keyboard
    /// focus is currently on monitor A.
    ///
    /// Implemented by temporarily redirecting `focused_monitor` to the
    /// target and delegating to [`switch_workspace`], which already
    /// handles the "already visible elsewhere" / "currently hidden" /
    /// "no-op" cases. The focus shift survives the call so the user's
    /// keyboard focus follows their click — matching how clicking on a
    /// monitor in Windows itself focuses that display.
    pub fn switch_workspace_on_monitor(
        &mut self,
        target: WorkspaceId,
        clicked_mid: MonitorId,
    ) -> Result<()> {
        if !self.monitors.contains_key(&clicked_mid) {
            return Err(eyre!(
                "switch_workspace_on_monitor: monitor `{}` not present",
                clicked_mid.0
            ));
        }
        self.focused_monitor = Some(clicked_mid);
        self.switch_workspace(target)
    }

    pub(super) fn swap_workspace_onto_monitor(
        &mut self,
        mid: &MonitorId,
        incoming: WorkspaceId,
    ) -> Result<()> {
        // Resolve the workspace currently on this monitor (the "outgoing" one).
        let outgoing = {
            let m = self
                .monitors
                .get(mid)
                .ok_or_else(|| eyre!("monitor missing"))?;
            m.current_workspace
        };

        // Collect outgoing window IDs first so we can drop the workspace borrow
        // before mutating `self.windows`.
        let outgoing_ids: Vec<WindowId> = self
            .workspaces
            .get(&outgoing)
            .map(|ws| ws.all_windows())
            .unwrap_or_default();

        // Hide every window of the outgoing workspace. The platform layer
        // uses ShowWindowAsync(SW_HIDE) because DWM cloaking is denied
        // cross-process on Windows 11; ShowWindow works for all apps and
        // also removes them from the taskbar while hidden — standard
        // workspace semantics.
        self.record_before_hiding(&outgoing_ids);
        for id in &outgoing_ids {
            self.hide_managed(*id);
        }
        if let Some(ws) = self.workspaces.get_mut(&outgoing) {
            ws.active_monitor = None;
        }

        // Bind the incoming workspace to this monitor.
        let incoming_ids: Vec<WindowId> = self
            .workspaces
            .get(&incoming)
            .map(|ws| ws.all_windows())
            .unwrap_or_default();
        self.bind_workspace_to_monitor(incoming, mid);
        for id in &incoming_ids {
            self.show_managed(*id);
        }

        if let Some(m) = self.monitors.get_mut(mid) {
            m.current_workspace = incoming;
        }

        self.retile_workspace(incoming)?;

        // Focus the incoming workspace's tracked focused window if any.
        let new_focus = self
            .workspaces
            .get(&incoming)
            .and_then(|w| w.tree.focused());
        self.apply_focus_borders(new_focus);
        self.focused_window = new_focus;
        if let Some(w) = new_focus {
            let _ = dwmend_platform::window::Window(w.0).focus();
        }
        Ok(())
    }

    fn swap_workspaces_between_monitors(
        &mut self,
        focused_mid: MonitorId,
        other_mid: MonitorId,
        target: WorkspaceId,
    ) -> Result<()> {
        // The focused monitor's current workspace will trade places with
        // `target` (which lives on `other_mid`).
        let focused_current = self
            .monitors
            .get(&focused_mid)
            .map(|m| m.current_workspace)
            .ok_or_else(|| eyre!("focused monitor missing"))?;

        // Re-bind both workspaces.
        self.bind_workspace_to_monitor(focused_current, &other_mid);
        self.bind_workspace_to_monitor(target, &focused_mid);
        if let Some(m) = self.monitors.get_mut(&focused_mid) {
            m.current_workspace = target;
        }
        if let Some(m) = self.monitors.get_mut(&other_mid) {
            m.current_workspace = focused_current;
        }
        // Retile both — neither needs un-hiding (both were visible already).
        self.retile_workspace(focused_current)?;
        self.retile_workspace(target)?;

        let new_focus = self.workspaces.get(&target).and_then(|w| w.tree.focused());
        self.apply_focus_borders(new_focus);
        self.focused_window = new_focus;
        if let Some(w) = new_focus {
            let _ = dwmend_platform::window::Window(w.0).focus();
        }
        Ok(())
    }

    /// Move the focused window to `target` and **follow the focus**: after
    /// the move the user is on the target workspace with the moved window
    /// focused. If `target` is hidden it is surfaced on the focused monitor
    /// (hiding whatever was there); if `target` is already visible on
    /// another monitor, the focused monitor shifts to that monitor. Floating
    /// windows stay floating.
    pub fn move_focused_to_workspace(&mut self, target: WorkspaceId) -> Result<()> {
        let Some(id) = self.focused_window else {
            return Ok(());
        };
        let Some(src_ws) = self.workspace_of_window(id) else {
            return Ok(());
        };
        if src_ws == target {
            return Ok(());
        }
        if !self.workspaces.contains_key(&target) {
            return Err(eyre!("workspace {} does not exist", target.0));
        }

        self.transfer_window(id, target)?;
        if self.monitor_of_workspace(target).is_none() {
            // Target hidden → surface it on the focused monitor. This hides
            // whatever was there, shows target's windows (the moved one is
            // already visible) and retiles target.
            let focused_mid = self
                .focused_monitor
                .clone()
                .ok_or_else(|| eyre!("no focused monitor"))?;
            self.swap_workspace_onto_monitor(&focused_mid, target)?;
        }
        self.focus_window(id);
        Ok(())
    }

    /// Move `id` to `target`, keeping it tiled or floating, and retile both
    /// workspaces. Doesn't change focus or visibility: callers decide
    /// whether focus follows and whether the window should be shown.
    pub(super) fn transfer_window(&mut self, id: WindowId, target: WorkspaceId) -> Result<()> {
        let Some((src, mode)) = self.windows.get(&id).map(|mw| (mw.workspace, mw.mode)) else {
            return Ok(());
        };
        if src == target {
            return Ok(());
        }
        if !self.workspaces.contains_key(&target) {
            return Err(eyre!("workspace {} does not exist", target.0));
        }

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
            mw.workspace = target;
        }

        // A window that's out of the layout (minimised, or hidden by its app)
        // rejoins it on `soft_restore`.
        if placed {
            match mode {
                WindowMode::Tiled => {
                    let area = self.layout_area_for(target);
                    if let Some(ws) = self.workspaces.get_mut(&target) {
                        ws.tree.insert(id, area);
                    }
                }
                WindowMode::Floating => {
                    let rect = float_rect.unwrap_or(FALLBACK_FLOAT_RECT);
                    let rect = match self.workspace_work_area(target) {
                        Some(area) => rect.place_within(area),
                        None => rect,
                    };
                    if let Some(ws) = self.workspaces.get_mut(&target) {
                        ws.floating.push((id, rect));
                    }
                }
            }
        }

        self.retile_workspace(src)?;
        self.retile_workspace(target)
    }

    /// Send `id` to `target` without following it. If the window held focus
    /// and its new workspace is hidden, focus returns to the workspace it left.
    pub fn send_window_to_workspace(&mut self, id: WindowId, target: WorkspaceId) -> Result<()> {
        let Some(src) = self.workspace_of_window(id) else {
            return Ok(());
        };
        self.transfer_window(id, target)?;
        if self
            .workspaces
            .get(&target)
            .is_some_and(|ws| ws.is_visible())
        {
            self.show_managed(id);
            return Ok(());
        }
        self.hide_managed(id);
        if self.focused_window == Some(id) {
            self.focus_left_behind(src, true);
        }
        Ok(())
    }

    /// Send the focused window to `target` and stay put: focus moves to the
    /// next window on the workspace it left. If `target` is visible on
    /// another monitor and nothing is left behind, focus stays with the
    /// window.
    pub fn send_focused_to_workspace(&mut self, target: WorkspaceId) -> Result<()> {
        let Some(id) = self.focused_window else {
            return Ok(());
        };
        let Some(src) = self.workspace_of_window(id) else {
            return Ok(());
        };
        if src == target {
            return Ok(());
        }
        if !self.workspaces.contains_key(&target) {
            return Err(eyre!("workspace {} does not exist", target.0));
        }
        self.send_window_to_workspace(id, target)?;
        if self.focused_window == Some(id) {
            self.focus_left_behind(src, false);
        }
        Ok(())
    }

    /// Focus the window the layout of `src` now considers focused. With
    /// nothing left there, `clear_if_empty` decides whether focus is
    /// dropped or stays where it was.
    fn focus_left_behind(&mut self, src: WorkspaceId, clear_if_empty: bool) {
        let next = self.workspaces.get(&src).and_then(|ws| ws.tree.focused());
        if next.is_none() && !clear_if_empty {
            return;
        }
        self.apply_focus_borders(next);
        self.focused_window = next;
        if let Some(w) = next {
            let _ = dwmend_platform::window::Window(w.0).focus();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Gaps;
    use crate::window::{Fullscreen, ManagedWindow};
    use dwmend_platform::Rect;
    use dwmend_platform::monitor::MonitorInfo;
    use std::collections::VecDeque;
    use std::time::Instant;

    fn monitor(idx: i32) -> MonitorInfo {
        let bounds = Rect::new(idx * 1920, 0, 1920, 1080);
        MonitorInfo {
            hmonitor: idx as isize,
            stable_id: format!("M{idx}"),
            friendly_name: String::new(),
            bounds,
            work_area: bounds,
            dpi: 96,
            primary: idx == 0,
        }
    }

    /// Monitors M0 and M1 showing workspaces 1 and 2 of 5, with windows on
    /// workspaces 1, 2, 3 and 5.
    fn wm() -> WindowManager {
        let mut wm = WindowManager::new(
            vec![monitor(0), monitor(1)],
            5,
            Gaps::default(),
            AlreadyVisibleBehaviour::Swap,
        )
        .unwrap();
        for ws in [1, 2, 3, 5] {
            let id = WindowId(ws as isize);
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
                    pending_echoes: VecDeque::new(),
                    admitted_at: Instant::now(),
                    rule_matched: false,
                    fullscreen: Fullscreen::No,
                },
            );
        }
        wm
    }

    fn resolve(wm: &WindowManager, target: WorkspaceTarget, monitor: &str) -> Result<u32> {
        let mid = MonitorId(monitor.into());
        wm.resolve_workspace(target, Some(&mid)).map(|ws| ws.0)
    }

    #[test]
    fn next_and_prev_visit_workspaces_with_windows_not_shown_elsewhere() {
        let wm = wm();
        // From 1: 2 is on M1, so 3; going down wraps round to 5.
        assert_eq!(resolve(&wm, WorkspaceTarget::Next, "M0").unwrap(), 3);
        assert_eq!(resolve(&wm, WorkspaceTarget::Prev, "M0").unwrap(), 5);
        // From 2: 1 is on M0, so 5, wrapping.
        assert_eq!(resolve(&wm, WorkspaceTarget::Prev, "M1").unwrap(), 5);
        // The focused monitor when none is given.
        assert_eq!(
            wm.resolve_workspace(WorkspaceTarget::Next, None).unwrap(),
            WorkspaceId(3)
        );
    }

    #[test]
    fn next_stays_put_with_nowhere_to_go() {
        let mut wm = wm();
        wm.windows.retain(|id, _| id.0 <= 2);
        assert_eq!(resolve(&wm, WorkspaceTarget::Next, "M0").unwrap(), 1);
        assert_eq!(resolve(&wm, WorkspaceTarget::Prev, "M1").unwrap(), 2);
    }

    #[test]
    fn back_and_forth_returns_to_the_monitors_previous_workspace() {
        let mut wm = wm();
        assert!(resolve(&wm, WorkspaceTarget::BackAndForth, "M0").is_err());
        let m0 = MonitorId("M0".into());
        wm.monitors.get_mut(&m0).unwrap().current_workspace = WorkspaceId(3);
        wm.note_workspaces();
        assert_eq!(
            resolve(&wm, WorkspaceTarget::BackAndForth, "M0").unwrap(),
            1
        );
        // M1 didn't change, so it has nowhere to go back to.
        assert!(resolve(&wm, WorkspaceTarget::BackAndForth, "M1").is_err());
        // Noting again without a change keeps it; going back flips it.
        wm.note_workspaces();
        wm.monitors.get_mut(&m0).unwrap().current_workspace = WorkspaceId(1);
        wm.note_workspaces();
        assert_eq!(
            resolve(&wm, WorkspaceTarget::BackAndForth, "M0").unwrap(),
            3
        );
    }

    #[test]
    fn workspace_names_apply_by_number() {
        let mut wm = wm();
        let names: BTreeMap<String, String> = [
            ("1", "web"),
            (" 3 ", " chat "),
            ("4", ""),
            ("9", "nowhere"),
            ("x", "bad"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        wm.set_workspace_names(&names);
        let name = |n| wm.workspaces[&WorkspaceId(n)].name.clone();
        assert_eq!(name(1).as_deref(), Some("web"));
        assert_eq!(name(3).as_deref(), Some("chat"));
        assert_eq!(name(4), None);
        // A reload without names clears them.
        wm.set_workspace_names(&BTreeMap::new());
        assert_eq!(wm.workspaces[&WorkspaceId(1)].name, None);
    }
}
