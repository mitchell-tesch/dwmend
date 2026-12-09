//! Showing and hiding managed windows, and reacting when an app shows a
//! window DWMend is keeping hidden.
//!
//! Every hide/show goes through [`WindowManager::hide_managed`] /
//! [`WindowManager::show_managed`] so the window's `pending_echoes` record
//! what we asked for. `ShowWindowAsync` completes later on the app's own
//! thread, and the event handlers use that record to tell our own
//! (possibly overtaken) operations apart from the app's.

use super::{HiddenActivationBehaviour, WindowManager};
use crate::ids::{WindowId, WorkspaceId};
use color_eyre::Result;
use std::collections::BTreeSet;
use std::time::Instant;

impl WindowManager {
    /// Make sure the crash-recovery snapshot lists `ids` before they're
    /// hidden, writing it now if it doesn't. The periodic snapshot runs
    /// after each command, so without this a crash or hang partway through
    /// a workspace switch would leave the windows it had just hidden out of
    /// the snapshot, and the next start couldn't show them again. Callers
    /// about to hide several windows pass them all, for a single write.
    pub(super) fn record_before_hiding(&mut self, ids: &[WindowId]) {
        if !self.snapshot_ahead
            || ids
                .iter()
                .all(|id| self.recorded_hidden.binary_search(&id.0).is_ok())
        {
            return;
        }
        let mut all = self.hidden_window_ids();
        all.extend(ids.iter().map(|id| id.0));
        all.sort_unstable();
        all.dedup();
        // One retry rides out a brief lock on the file (antivirus, sync
        // clients). If that fails too the windows are hidden anyway: the
        // periodic snapshot after this command will try again, so they're
        // only lost if DWMend also dies before then.
        let result = crate::recovery::save_ahead(&all).or_else(|e| {
            tracing::debug!(error = %e, "recovery snapshot write failed; retrying");
            std::thread::sleep(std::time::Duration::from_millis(50));
            crate::recovery::save_ahead(&all)
        });
        match result {
            Ok(()) => self.recorded_hidden = all,
            Err(e) => {
                tracing::warn!(error = %e, "recovery snapshot write failed");
                if !self.snapshot_failure_shown {
                    self.snapshot_failure_shown = true;
                    crate::ui::toast::show(
                        crate::ui::toast::ToastLevel::Warn,
                        format!(
                            "Couldn't save the list of hidden windows, so a crash might \
                             leave some hidden: {e}"
                        ),
                    );
                }
            }
        }
    }

    /// The periodic snapshot has queued `ids` (sorted), the exact hidden
    /// set, which replaces what's on disk.
    pub fn snapshot_queued(&mut self, ids: Vec<isize>) {
        self.recorded_hidden = ids;
    }

    /// A window asked for attention (`FlashWindowEx`, e.g. a chat or call).
    /// Its taskbar button is gone while its workspace is hidden, so the
    /// bar lights that workspace's pill instead, until the window is
    /// focused. True if that changed anything.
    pub fn window_flashed(&mut self, id: WindowId) -> bool {
        self.windows.contains_key(&id)
            && self.focused_window != Some(id)
            && self.attention.insert(id)
    }

    /// Workspaces with a window that wants attention.
    pub fn attention_workspaces(&self) -> BTreeSet<WorkspaceId> {
        self.attention
            .iter()
            .filter(|id| self.focused_window != Some(**id))
            .filter_map(|id| self.windows.get(id).map(|mw| mw.workspace))
            .collect()
    }

    /// Hide a managed window (its workspace left the screen, or it's behind
    /// its stack's focused member). No-op if DWMend already hid it.
    pub(super) fn hide_managed(&mut self, id: WindowId) {
        if self.windows.get(&id).is_some_and(|mw| !mw.hidden_by_us) {
            self.force_hide(id);
        }
    }

    /// Hide a managed window even if DWMend already counts it as hidden, for
    /// when an app has shown it again behind DWMend's back.
    pub fn force_hide(&mut self, id: WindowId) {
        if !self.windows.contains_key(&id) {
            return;
        }
        self.record_before_hiding(&[id]);
        let Some(mw) = self.windows.get_mut(&id) else {
            return;
        };
        mw.hidden_by_us = true;
        mw.expect_echo(false, Instant::now());
        if let Err(e) = dwmend_platform::window::Window(id.0).hide() {
            tracing::warn!(hwnd = format!("{:#x}", id.0), error = %e, "hide failed");
        }
    }

    /// Show a window DWMend hid, without activating it. No-op otherwise. If
    /// Windows refuses, the window still counts as hidden by DWMend, so it
    /// stays in the crash-recovery snapshot.
    pub(super) fn show_managed(&mut self, id: WindowId) {
        let Some(mw) = self.windows.get_mut(&id) else {
            return;
        };
        if !mw.hidden_by_us {
            return;
        }
        mw.hidden_by_us = false;
        mw.expect_echo(true, Instant::now());
        if let Err(e) = dwmend_platform::window::Window(id.0).show() {
            tracing::warn!(hwnd = format!("{:#x}", id.0), error = %e, "show failed");
            mw.hidden_by_us = true;
            mw.pending_echoes.pop_back();
        }
    }

    /// An app showed a window DWMend was keeping hidden — typically a
    /// browser on another workspace opening a link clicked elsewhere.
    /// Depending on `on_hidden_activation`, bring its workspace to the
    /// focused monitor or move the window here, then focus it. A hidden
    /// stack member on a visible workspace becomes its stack's visible member.
    pub fn activate_hidden_window(&mut self, id: WindowId) -> Result<()> {
        let Some(ws_id) = self.workspace_of_window(id) else {
            return Ok(());
        };
        // The app already made it visible: record that, rather than issuing
        // a redundant show whose event would never arrive.
        if let Some(mw) = self.windows.get_mut(&id) {
            mw.hidden_by_us = false;
            mw.pending_echoes.clear();
        }
        tracing::info!(
            hwnd = format!("{:#x}", id.0),
            workspace = ws_id.0,
            behaviour = ?self.on_hidden_activation,
            "app brought a hidden window forward"
        );

        if self
            .workspaces
            .get(&ws_id)
            .is_some_and(|ws| ws.is_visible())
        {
            // Retiling with it as the stack's focused member hides the
            // previously visible member.
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.tree.focus(id);
            }
            self.retile_workspace(ws_id)?;
        } else {
            match self.on_hidden_activation {
                HiddenActivationBehaviour::Switch => {
                    if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                        ws.tree.focus(id);
                    }
                    self.switch_workspace(ws_id)?;
                }
                HiddenActivationBehaviour::MoveHere => {
                    if let Some(target) = self.focused_workspace_id() {
                        self.transfer_window(id, target)?;
                    }
                }
            }
        }
        // Covers floating windows too, which the tree can't focus.
        self.focus_window(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::ids::{WindowId, WorkspaceId};
    use crate::state::{AlreadyVisibleBehaviour, Gaps, WindowManager};
    use crate::window::{Fullscreen, ManagedWindow, WindowMode};
    use dwmend_platform::Rect;
    use dwmend_platform::monitor::MonitorInfo;
    use std::collections::VecDeque;
    use std::time::Instant;

    #[test]
    fn a_window_windows_refuses_to_show_stays_in_the_snapshot() {
        let mut wm = one_window_wm(true);
        let id = WindowId(0x7FFF_FFF0);
        wm.restore_all_managed_windows();
        assert_eq!(wm.hidden_window_ids(), [id.0]);
        assert!(wm.windows[&id].pending_echoes.is_empty());
    }

    #[test]
    fn a_flash_marks_its_workspace_until_the_window_is_focused() {
        let mut wm = one_window_wm(true);
        let id = WindowId(0x7FFF_FFF0);
        assert!(!wm.window_flashed(WindowId(1)), "not managed");
        assert!(wm.window_flashed(id));
        assert!(!wm.window_flashed(id), "already marked");
        assert_eq!(wm.attention_workspaces(), [WorkspaceId(2)].into());
        wm.focused_window = Some(id);
        assert!(wm.attention_workspaces().is_empty(), "focused");
        wm.note_focus();
        wm.focused_window = None;
        assert!(wm.attention_workspaces().is_empty(), "cleared by focus");
        // A focused window's own flash doesn't count.
        wm.focused_window = Some(id);
        assert!(!wm.window_flashed(id));
    }

    /// A WM with one monitor showing workspace 1, and one window (not a
    /// real handle) on workspace 2.
    fn one_window_wm(hidden_by_us: bool) -> WindowManager {
        let bounds = Rect::new(0, 0, 1920, 1080);
        let monitor = MonitorInfo {
            hmonitor: 1,
            stable_id: "M1".into(),
            friendly_name: String::new(),
            bounds,
            work_area: bounds,
            dpi: 96,
            primary: true,
        };
        let mut wm = WindowManager::new(
            vec![monitor],
            2,
            Gaps::default(),
            AlreadyVisibleBehaviour::Swap,
        )
        .unwrap();
        // Not a real window handle, so ShowWindowAsync fails.
        let id = WindowId(0x7FFF_FFF0);
        wm.windows.insert(
            id,
            ManagedWindow {
                id,
                workspace: WorkspaceId(2),
                mode: WindowMode::Tiled,
                title: String::new(),
                class: String::new(),
                exe_name: String::new(),
                hidden_by_us,
                pending_echoes: VecDeque::new(),
                admitted_at: Instant::now(),
                rule_matched: false,
                fullscreen: Fullscreen::No,
            },
        );
        wm
    }
}
