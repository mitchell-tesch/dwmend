//! Showing and hiding managed windows, and reacting when an app shows a
//! window DWMend is keeping hidden.
//!
//! Every hide/show goes through [`WindowManager::hide_managed`] /
//! [`WindowManager::show_managed`] so the window's `pending_echoes` record
//! what we asked for. `ShowWindowAsync` completes later on the app's own
//! thread, and the event handlers use that record to tell our own
//! (possibly overtaken) operations apart from the app's.

use super::{HiddenActivationBehaviour, WindowManager};
use crate::ids::WindowId;
use color_eyre::Result;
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
        match crate::recovery::save_ahead(&all) {
            Ok(()) => self.recorded_hidden = all,
            Err(e) => tracing::warn!(error = %e, "recovery snapshot write failed"),
        }
    }

    /// The periodic snapshot has queued `ids` (sorted), the exact hidden
    /// set, which replaces what's on disk.
    pub fn snapshot_queued(&mut self, ids: Vec<isize>) {
        self.recorded_hidden = ids;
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

    /// Show a window DWMend hid, without activating it. No-op otherwise.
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
