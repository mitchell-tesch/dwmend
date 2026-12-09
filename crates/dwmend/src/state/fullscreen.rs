//! Full-screen windows: an F11 browser, a full-screen video or a borderless
//! game. Such a window keeps its tile or float slot, but the layout leaves
//! its geometry alone; the focus border hides while it's focused, and the
//! bar hides on its monitor while it's on top there.

use super::WindowManager;
use crate::ids::WindowId;
use crate::window::Fullscreen;
use color_eyre::Result;
use color_eyre::eyre::eyre;
use std::collections::BTreeSet;

impl WindowManager {
    /// Re-read whether the app has made `id` full screen, and apply a change.
    /// Returns true if its state changed. Windows made full screen with
    /// `toggle_fullscreen` keep that state until toggled back.
    pub fn check_fullscreen(&mut self, id: WindowId) -> bool {
        let Some(mw) = self.windows.get(&id) else {
            return false;
        };
        if mw.fullscreen == Fullscreen::Toggled || mw.hidden_by_us {
            return false;
        }
        let now = if dwmend_platform::window::Window(id.0).is_fullscreen() {
            Fullscreen::App
        } else {
            Fullscreen::No
        };
        if now == mw.fullscreen {
            return false;
        }
        self.set_fullscreen(id, now);
        true
    }

    /// Re-check every managed window, e.g. after resuming from a pause.
    pub fn recheck_fullscreen_all(&mut self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        for id in ids {
            self.check_fullscreen(id);
        }
    }

    /// Make the focused window cover its monitor, or put it back in its
    /// slot. A window the app itself made full screen is refused: it has to
    /// leave full screen the app's own way.
    pub fn toggle_fullscreen(&mut self) -> Result<()> {
        let id = self
            .focused_window
            .ok_or_else(|| eyre!("no window is focused"))?;
        let current = self
            .windows
            .get(&id)
            .map(|mw| mw.fullscreen)
            .ok_or_else(|| eyre!("the focused window isn't managed"))?;
        let next = match current {
            Fullscreen::App => {
                return Err(eyre!(
                    "the app made this window full screen; leave it with the app's own key \
                     (such as F11 or Esc)"
                ));
            }
            Fullscreen::Toggled => Fullscreen::No,
            Fullscreen::No => Fullscreen::Toggled,
        };
        self.set_fullscreen(id, next);
        Ok(())
    }

    fn set_fullscreen(&mut self, id: WindowId, state: Fullscreen) {
        let Some(mw) = self.windows.get_mut(&id) else {
            return;
        };
        mw.fullscreen = state;
        let ws_id = mw.workspace;
        tracing::info!(
            hwnd = format!("{:#x}", id.0),
            ?state,
            "full-screen state changed"
        );
        // Leaving full screen puts the window back in its slot; toggling it
        // on makes it cover the monitor. Retiling also redraws or hides the
        // focus border.
        let _ = self.retile_workspace(ws_id);
        if self.focused_window == Some(id) {
            self.refresh_focus_border();
        }
    }

    /// One of the watched windows moved or resized (see
    /// [`watched_windows`](Self::watched_windows)): re-check which are full
    /// screen and keep the border on the focused one. Returns true if a
    /// full-screen state changed.
    pub fn watched_window_moved(&mut self) -> bool {
        let mut changed = false;
        for hwnd in self.watched_windows() {
            changed |= self.check_fullscreen(WindowId(hwnd));
        }
        // A window being minimised or hidden is about to lose focus anyway.
        if let Some(id) = self.focused_window
            && self.windows.get(&id).is_some_and(|mw| !mw.hidden_by_us)
            && !dwmend_platform::window::Window(id.0).is_minimized()
        {
            self.refresh_focus_border();
        }
        changed
    }

    /// The windows whose location changes DWMend follows: the focused one,
    /// for the border and to notice it going full screen, and those the app
    /// made full screen, to notice them leaving it.
    pub fn watched_windows(&self) -> Vec<isize> {
        let mut watched: Vec<isize> = self.focused_window.map(|id| id.0).into_iter().collect();
        watched.extend(
            self.windows
                .values()
                .filter(|mw| {
                    mw.fullscreen == Fullscreen::App
                        && !mw.hidden_by_us
                        && Some(mw.id) != self.focused_window
                })
                .map(|mw| mw.id.0),
        );
        watched
    }

    /// Record the focused window as its workspace's most recently focused.
    pub fn note_focus(&mut self) {
        if let Some(id) = self.focused_window {
            self.attention.remove(&id);
        }
        if let Some(id) = self.focused_window
            && let Some(ws_id) = self.workspace_of_window(id)
            && let Some(ws) = self.workspaces.get_mut(&ws_id)
        {
            ws.last_focused = Some(id);
        }
    }

    /// Stable ids of the monitors whose workspace has a full-screen window
    /// on top, i.e. it's the window there that most recently had focus.
    pub fn fullscreen_monitors(&self) -> BTreeSet<String> {
        self.monitors
            .values()
            .filter(|m| {
                let Some(ws) = self.workspaces.get(&m.current_workspace) else {
                    return false;
                };
                ws.last_focused
                    .and_then(|id| self.windows.get(&id))
                    .is_some_and(|mw| {
                        mw.fullscreen != Fullscreen::No
                            && mw.workspace == ws.id
                            && !mw.hidden_by_us
                            && self.is_in_layout(mw.id)
                    })
            })
            .map(|m| m.id.0.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::WorkspaceId;
    use crate::state::{AlreadyVisibleBehaviour, Gaps};
    use crate::window::{ManagedWindow, WindowMode};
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

    /// Two monitors showing workspaces 1 and 2, with tiled windows 1 and 2
    /// on workspace 1 (window 2 full screen) and 3 on workspace 2.
    fn wm() -> WindowManager {
        let mut wm = WindowManager::new(
            vec![monitor(0), monitor(1)],
            3,
            Gaps::default(),
            AlreadyVisibleBehaviour::Swap,
        )
        .unwrap();
        for (id, ws, fullscreen) in [
            (1, 1, Fullscreen::No),
            (2, 1, Fullscreen::App),
            (3, 2, Fullscreen::No),
        ] {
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
                    pending_echoes: VecDeque::new(),
                    admitted_at: Instant::now(),
                    rule_matched: false,
                    fullscreen,
                },
            );
            let area = Rect::new(0, 0, 1920, 1080);
            wm.workspaces
                .get_mut(&WorkspaceId(ws))
                .unwrap()
                .tree
                .insert(id, area);
        }
        wm
    }

    fn focus(wm: &mut WindowManager, id: isize) {
        wm.focused_window = Some(WindowId(id));
        wm.note_focus();
    }

    #[test]
    fn the_bar_hides_only_while_the_fullscreen_window_is_on_top() {
        let mut wm = wm();
        focus(&mut wm, 2);
        let m0: BTreeSet<String> = ["M0".to_string()].into();
        assert_eq!(wm.fullscreen_monitors(), m0);
        // Focus on the other monitor doesn't bring the bar back.
        focus(&mut wm, 3);
        assert_eq!(wm.fullscreen_monitors(), m0);
        // Another window on the same workspace comes above it.
        focus(&mut wm, 1);
        assert!(wm.fullscreen_monitors().is_empty());
    }

    #[test]
    fn the_bar_comes_back_when_the_window_leaves_its_slot_or_screen() {
        let mut wm = wm();
        focus(&mut wm, 2);
        wm.workspaces
            .get_mut(&WorkspaceId(1))
            .unwrap()
            .tree
            .remove(WindowId(2));
        assert!(wm.fullscreen_monitors().is_empty(), "minimised");

        let mut wm = super::tests::wm();
        focus(&mut wm, 2);
        wm.windows.get_mut(&WindowId(2)).unwrap().fullscreen = Fullscreen::No;
        assert!(wm.fullscreen_monitors().is_empty(), "left full screen");
    }

    #[test]
    fn watches_the_focused_window_and_app_fullscreen_ones() {
        let mut wm = wm();
        focus(&mut wm, 3);
        assert_eq!(wm.watched_windows(), [3, 2]);
        focus(&mut wm, 2);
        assert_eq!(wm.watched_windows(), [2]);
        wm.windows.get_mut(&WindowId(2)).unwrap().hidden_by_us = true;
        focus(&mut wm, 1);
        assert_eq!(wm.watched_windows(), [1]);
    }
}
