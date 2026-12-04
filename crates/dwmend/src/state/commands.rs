//! Intra-workspace commands: focus / move / resize within the BSP tree,
//! monocle and stack toggles, float toggle, and close.

use super::{FALLBACK_FLOAT_RECT, WindowManager};
use crate::commands::PeekScope;
use crate::ids::{WindowId, WorkspaceId};
use crate::window::WindowMode;
use color_eyre::Result;
use color_eyre::eyre::eyre;
use dwmend_layout::bsp::LayoutMode;
use dwmend_platform::{Direction, Rect};

impl WindowManager {
    pub fn focus_direction(&mut self, dir: Direction) -> Result<()> {
        // Peek interception: while the picker is open, directional
        // focus keys move the highlight on its grid instead of moving
        // WM focus.
        if crate::ui::peek::is_open() {
            crate::ui::peek::navigate(dir);
            return Ok(());
        }
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        let work_area = self.workspace_work_area(ws_id).unwrap_or_default();
        let current_focus = self.focused_window;
        let next = self
            .workspaces
            .get_mut(&ws_id)
            .and_then(|ws| ws.tree.focus_in_direction(dir, work_area));
        tracing::debug!(
            ?dir,
            workspace = ws_id.0,
            current = ?current_focus.map(|w| format!("{:#x}", w.0)),
            next = ?next.map(|w| format!("{:#x}", w.0)),
            "focus_direction"
        );
        if let Some(t) = next {
            self.apply_focus_borders(Some(t));
            self.focused_window = Some(t);
            match dwmend_platform::window::Window(t.0).focus() {
                Ok(()) => {}
                Err(e) => {
                    tracing::warn!(error = %e, hwnd = format!("{:#x}", t.0), "SetForegroundWindow failed")
                }
            }
        } else {
            // Nothing further that way here: carry on to the next monitor.
            self.focus_across_monitors(dir);
        }
        Ok(())
    }

    // ---- structural commands inside a workspace -------------------------

    pub fn move_focused_direction(&mut self, dir: Direction) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        let Some(focused) = self.focused_window else {
            tracing::debug!(?dir, "move_focused_direction: no focused window");
            return Ok(());
        };

        // Floating-window branch: translate the stored absolute rect.
        // The next `retile_workspace` clamps the rect into the workspace's
        // work area via `Rect::clamp_inside`, so we don't need to bound
        // here — the user can hammer the key past the screen edge and
        // the window simply stops at the edge.
        if matches!(
            self.windows.get(&focused).map(|mw| mw.mode),
            Some(WindowMode::Floating)
        ) {
            // 32-px step matches the resize default and komorebi's
            // floating-move keybinding default. Hard-coded because the
            // grammar `move <dir>` doesn't carry a delta; if a user
            // wants finer control they can use `resize` for size +
            // multiple `move` presses for position.
            const STEP: i32 = 32;
            let (dx, dy) = match dir {
                Direction::Left => (-STEP, 0),
                Direction::Right => (STEP, 0),
                Direction::Up => (0, -STEP),
                Direction::Down => (0, STEP),
            };
            let mut moved = false;
            if let Some(ws) = self.workspaces.get_mut(&ws_id)
                && let Some(entry) = ws.floating.iter_mut().find(|(w, _)| *w == focused)
            {
                entry.1.x += dx;
                entry.1.y += dy;
                moved = true;
            }
            tracing::debug!(
                ?dir,
                workspace = ws_id.0,
                hwnd = format!("{:#x}", focused.0),
                moved,
                "move_focused_direction (floating)"
            );
            if moved {
                self.retile_workspace(ws_id)?;
            }
            return Ok(());
        }

        let work_area = self.workspace_work_area(ws_id).unwrap_or_default();
        let moved = self
            .workspaces
            .get_mut(&ws_id)
            .map(|ws| ws.tree.move_in_direction(focused, dir, work_area))
            .unwrap_or(false);
        tracing::debug!(
            ?dir,
            workspace = ws_id.0,
            hwnd = format!("{:#x}", focused.0),
            moved,
            "move_focused_direction"
        );
        if moved {
            self.retile_workspace(ws_id)?;
        } else {
            // At the edge of the layout: carry on to the next monitor.
            self.move_window_across_monitors(focused, dir)?;
        }
        Ok(())
    }

    pub fn resize_focused(&mut self, dir: Direction, delta_px: i32) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        let Some(focused) = self.focused_window else {
            return Ok(());
        };

        // Floating-window branch: change the rect's size + (for left/up)
        // its origin. `resize right +N` grows the right edge; `resize
        // left +N` grows the left edge (origin shifts left, width grows
        // by N). Width / height are clamped to a 64-px minimum so the
        // user can't accidentally shrink the window down to nothing.
        if matches!(
            self.windows.get(&focused).map(|mw| mw.mode),
            Some(WindowMode::Floating)
        ) {
            const MIN_DIM: i32 = 64;
            let mut resized = false;
            if let Some(ws) = self.workspaces.get_mut(&ws_id)
                && let Some(entry) = ws.floating.iter_mut().find(|(w, _)| *w == focused)
            {
                let r = &mut entry.1;
                match dir {
                    Direction::Right => r.w = (r.w + delta_px).max(MIN_DIM),
                    Direction::Down => r.h = (r.h + delta_px).max(MIN_DIM),
                    Direction::Left => {
                        // Grow / shrink the left edge by `delta_px`.
                        // Position moves left when delta_px > 0; if
                        // shrinking past MIN_DIM we cap so the right
                        // edge stays put.
                        let new_w = (r.w + delta_px).max(MIN_DIM);
                        let actual_delta = new_w - r.w;
                        r.x -= actual_delta;
                        r.w = new_w;
                    }
                    Direction::Up => {
                        let new_h = (r.h + delta_px).max(MIN_DIM);
                        let actual_delta = new_h - r.h;
                        r.y -= actual_delta;
                        r.h = new_h;
                    }
                }
                resized = true;
            }
            tracing::debug!(
                ?dir,
                delta_px,
                workspace = ws_id.0,
                hwnd = format!("{:#x}", focused.0),
                resized,
                "resize_focused (floating)"
            );
            if resized {
                self.retile_workspace(ws_id)?;
            }
            return Ok(());
        }

        let work_area = self.workspace_work_area(ws_id).unwrap_or_default();
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.tree.resize(focused, dir, delta_px, work_area);
        }
        self.retile_workspace(ws_id)
    }

    pub fn toggle_monocle(&mut self) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.monocle = !ws.monocle;
        }
        self.retile_workspace(ws_id)
    }

    /// Cycle the focused workspace's BSP layout mode (Dwindle ↔ Spiral),
    /// re-arranging its existing tiles as if they'd been opened in it.
    pub fn toggle_layout_mode(&mut self) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        let area = self.layout_area_for(ws_id);
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            let new_mode = match ws.tree.layout_mode() {
                LayoutMode::Dwindle => LayoutMode::Spiral,
                LayoutMode::Spiral => LayoutMode::Dwindle,
            };
            ws.tree.relayout(new_mode, area);
            tracing::info!(workspace = ws_id.0, mode = ?new_mode, "layout mode toggled");
            crate::ui::toast::show(
                crate::ui::toast::ToastLevel::Info,
                format!(
                    "Layout: {} (ws {})",
                    match new_mode {
                        LayoutMode::Dwindle => "dwindle",
                        LayoutMode::Spiral => "spiral",
                    },
                    ws_id.0
                ),
            );
        }
        self.retile_workspace(ws_id)
    }

    /// Flip the split holding the focused tile (side by side ↔ stacked).
    pub fn toggle_split(&mut self) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        let Some(focused) = self.focused_window else {
            return Ok(());
        };
        let flipped = self
            .workspaces
            .get_mut(&ws_id)
            .is_some_and(|ws| ws.tree.toggle_split(focused));
        if flipped {
            self.retile_workspace(ws_id)?;
        }
        Ok(())
    }

    /// Give every tile on the focused workspace the same area.
    pub fn balance(&mut self) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.tree.balance();
        }
        self.retile_workspace(ws_id)
    }

    /// Toggle stack mode on the focused tile. Smart by design: when the
    /// focused leaf has a Leaf or Stack as its immediate sibling under a
    /// Split, the two are merged into a single Stack so a single
    /// keypress produces a visible change. Only when the sibling is a
    /// subtree (or there is no sibling) does the toggle fall back to
    /// converting the focused leaf alone into a 1-member stack.
    ///
    /// Toggling a multi-member stack expands it back into a chain of
    /// vertical splits.
    pub fn toggle_stack(&mut self) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        let changed = self
            .workspaces
            .get_mut(&ws_id)
            .map(|ws| ws.tree.toggle_stack_focused())
            .unwrap_or(false);
        // Logged at info! (not debug!) so the user can confirm the
        // keybinding fires by tailing `%LOCALAPPDATA%\dwmend\dwmend.*.log`.
        tracing::info!(
            workspace = ws_id.0,
            changed,
            stack = ?self
                .workspaces
                .get(&ws_id)
                .and_then(|ws| ws.tree.focused_stack_info()),
            "toggle_stack"
        );
        if changed {
            // Toggling a multi-member stack off creates new Leaf nodes; the
            // currently-focused window id may have moved to a different
            // node. Re-resolve from the tree's focus pointer so the host's
            // `focused_window` stays in sync.
            let new_focus = self.workspaces.get(&ws_id).and_then(|ws| ws.tree.focused());
            if new_focus.is_some() {
                self.focused_window = new_focus;
            }
        }
        self.retile_workspace(ws_id)
    }

    /// Pull the neighbour in `dir` into the focused tile, forming or
    /// extending a Stack. Visible effect: the neighbour disappears (it's
    /// now hidden behind the focused stack member) and the focused tile
    /// expands to cover the neighbour's former area too.
    pub fn stack_swallow(&mut self, dir: Direction) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        let work_area = self.workspace_work_area(ws_id).unwrap_or_default();
        let swallowed = self
            .workspaces
            .get_mut(&ws_id)
            .map(|ws| ws.tree.stack_swallow_dir(dir, work_area))
            .unwrap_or(false);
        tracing::info!(workspace = ws_id.0, ?dir, swallowed, "stack_swallow");
        if swallowed {
            // The swallowed window becomes the focused stack member.
            let new_focus = self.workspaces.get(&ws_id).and_then(|ws| ws.tree.focused());
            if let Some(w) = new_focus {
                self.focused_window = Some(w);
                let _ = dwmend_platform::window::Window(w.0).focus();
            }
            self.retile_workspace(ws_id)?;
        }
        Ok(())
    }

    /// Pop the focused stack member out of its stack and back into a
    /// standalone tile via a fresh vertical split. Inverse of
    /// `stack_swallow`. No-op when the focused tile isn't a stack with
    /// more than one member.
    pub fn stack_pop(&mut self) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        let popped = self
            .workspaces
            .get_mut(&ws_id)
            .map(|ws| ws.tree.stack_pop_focused())
            .unwrap_or(false);
        tracing::info!(workspace = ws_id.0, popped, "stack_pop");
        if popped {
            let new_focus = self.workspaces.get(&ws_id).and_then(|ws| ws.tree.focused());
            if let Some(w) = new_focus {
                self.focused_window = Some(w);
                let _ = dwmend_platform::window::Window(w.0).focus();
            }
            self.retile_workspace(ws_id)?;
        }
        Ok(())
    }

    /// Cycle focus forward within the focused stack, if any.
    pub fn focus_stack_next(&mut self) -> Result<()> {
        self.cycle_stack(true)
    }

    /// Cycle focus backward within the focused stack, if any.
    pub fn focus_stack_prev(&mut self) -> Result<()> {
        self.cycle_stack(false)
    }

    fn cycle_stack(&mut self, forward: bool) -> Result<()> {
        let ws_id = self
            .focused_workspace_id()
            .ok_or_else(|| eyre!("no focused workspace"))?;
        let new_focus = self.workspaces.get_mut(&ws_id).and_then(|ws| {
            if forward {
                ws.tree.focus_stack_next()
            } else {
                ws.tree.focus_stack_prev()
            }
        });
        if let Some(w) = new_focus {
            self.focused_window = Some(w);
            // retile_workspace will un-hide the newly-focused stack member
            // and hide whichever member was visible before.
            self.retile_workspace(ws_id)?;
            // Bring OS focus to the new window so keyboard input goes to it.
            let _ = dwmend_platform::window::Window(w.0).focus();
        }
        Ok(())
    }

    pub fn toggle_float(&mut self) -> Result<()> {
        let Some(id) = self.focused_window else {
            return Ok(());
        };
        let Some(mode) = self.windows.get(&id).map(|mw| mw.mode) else {
            return Ok(());
        };
        self.set_floating(id, mode == WindowMode::Tiled)
    }

    /// Make `id` floating at its current on-screen rect, or tile it again.
    pub fn set_floating(&mut self, id: WindowId, floating: bool) -> Result<()> {
        let want = if floating {
            WindowMode::Floating
        } else {
            WindowMode::Tiled
        };
        let Some(mw) = self.windows.get_mut(&id) else {
            return Ok(());
        };
        if mw.mode == want {
            return Ok(());
        }
        mw.mode = want;
        let ws_id = mw.workspace;
        // Only windows currently in the layout move between the tree and the
        // floating list; a soft-removed one rejoins in its new mode later.
        if floating {
            let rect = dwmend_platform::window::Window(id.0)
                .visual_rect()
                .unwrap_or(FALLBACK_FLOAT_RECT);
            if let Some(ws) = self.workspaces.get_mut(&ws_id)
                && ws.tree.remove(id)
            {
                ws.floating.push((id, rect));
            }
        } else {
            let area = self.layout_area_for(ws_id);
            if let Some(ws) = self.workspaces.get_mut(&ws_id)
                && let Some(pos) = ws.floating.iter().position(|(w, _)| *w == id)
            {
                ws.floating.remove(pos);
                ws.tree.insert(id, area);
            }
        }
        self.retile_workspace(ws_id)
    }

    /// The user finished dragging or resizing a floating window with the
    /// mouse: remember where they put it, so the next retile doesn't snap it
    /// back. Dropping it on another monitor moves it to the workspace shown
    /// there. Returns whether the window changed workspace.
    pub fn floating_window_moved(&mut self, id: WindowId) -> Result<bool> {
        let Some(src) = self.workspace_of_window(id) else {
            return Ok(false);
        };
        let Ok(rect) = dwmend_platform::window::Window(id.0).visual_rect() else {
            return Ok(false);
        };
        let Some(entry) = self
            .workspaces
            .get_mut(&src)
            .and_then(|ws| ws.floating.iter_mut().find(|(w, _)| *w == id))
        else {
            return Ok(false);
        };
        entry.1 = rect;

        let dest = self
            .monitor_at_point(rect.center_x(), rect.center_y())
            .and_then(|mid| self.monitors.get(&mid))
            .map(|m| (m.id.clone(), m.current_workspace));
        match dest {
            Some((mid, ws_id)) if ws_id != src => {
                self.transfer_window(id, ws_id)?;
                self.focused_monitor = Some(mid);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// The user let go of a tiled window after dragging or resizing it with
    /// the mouse (or a snap). A move drops it on the tile under the pointer:
    /// the two swap, or on another monitor it joins that workspace there. A
    /// drag of an edge or corner moves the split(s) on that side. A window
    /// left maximised stays so until the layout next changes. Anything else
    /// snaps back. Returns whether the bar may need repainting.
    pub fn tiled_window_dropped(&mut self, id: WindowId) -> Result<bool> {
        let Some(ws_id) = self.workspace_of_window(id) else {
            return Ok(false);
        };
        let Some(work_area) = self.workspace_work_area(ws_id) else {
            return Ok(false); // not on screen
        };
        let win = dwmend_platform::window::Window(id.0);
        if win.is_maximized() {
            return Ok(false);
        }
        let gap = self.inner_gap(ws_id);
        let tile = self.workspaces.get(&ws_id).and_then(|ws| {
            (!ws.monocle)
                .then(|| ws.tree.compute(work_area, gap))
                .and_then(|tiles| tiles.into_iter().find(|(w, _)| *w == id))
                .map(|(_, r)| r)
        });
        let (Some(tile), Ok(now)) = (tile, win.visual_rect()) else {
            self.retile_workspace(ws_id)?;
            return Ok(false);
        };
        let drag = classify_drag(tile, now);
        tracing::debug!(hwnd = format!("{:#x}", id.0), ?drag, "tiled window dropped");
        match drag {
            Drag::Moved => {
                if let Some((x, y)) = dwmend_platform::window::cursor_pos() {
                    return self.drop_tile_at(id, ws_id, x, y);
                }
            }
            Drag::Edges(edges) => {
                if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                    for (edge, coord) in edges {
                        ws.tree.drag_edge(id, edge, coord, work_area, gap);
                    }
                }
            }
            Drag::Other => {}
        }
        self.retile_workspace(ws_id)?;
        Ok(false)
    }

    /// Drop tiled window `id` (from `src`) at screen point (`x`, `y`).
    fn drop_tile_at(&mut self, id: WindowId, src: WorkspaceId, x: i32, y: i32) -> Result<bool> {
        let Some(dest) = self
            .monitor_at_point(x, y)
            .and_then(|mid| self.monitors.get(&mid))
            .map(|m| m.current_workspace)
        else {
            self.retile_workspace(src)?;
            return Ok(false);
        };
        let under = self.tile_at(dest, x, y).filter(|w| *w != id);
        if dest == src {
            if let Some(other) = under
                && let Some(ws) = self.workspaces.get_mut(&src)
            {
                ws.tree.swap(id, other);
            }
            self.retile_workspace(src)?;
            return Ok(false);
        }
        // Another monitor: split the tile it was dropped on.
        if let Some(other) = under
            && let Some(ws) = self.workspaces.get_mut(&dest)
        {
            ws.tree.focus(other);
        }
        self.transfer_window(id, dest)?;
        self.focus_window(id);
        Ok(true)
    }

    /// The tile of `ws_id` (on screen, not in monocle) under a point.
    fn tile_at(&self, ws_id: WorkspaceId, x: i32, y: i32) -> Option<WindowId> {
        let ws = self.workspaces.get(&ws_id).filter(|ws| !ws.monocle)?;
        let area = self.workspace_work_area(ws_id)?;
        ws.tree
            .compute(area, self.inner_gap(ws_id))
            .into_iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(w, _)| w)
    }

    /// Re-read the on-screen rect of every visible floating window. Called
    /// on resume, so windows the user moved by hand while paused stay put.
    pub fn refresh_floating_rects(&mut self) {
        for ws in self.workspaces.values_mut() {
            if !ws.is_visible() {
                continue;
            }
            for (id, rect) in ws.floating.iter_mut() {
                if let Ok(r) = dwmend_platform::window::Window(id.0).visual_rect() {
                    *rect = r;
                }
            }
        }
    }

    pub fn close_focused(&self) -> Result<()> {
        let Some(id) = self.focused_window else {
            return Ok(());
        };
        dwmend_platform::window::Window(id.0).close()
    }

    /// Open the peek picker if closed; dismiss it if open. The
    /// picker shows every managed window (tiled + floating, including
    /// stack members other than the active one) on the focused
    /// workspace, or with [`PeekScope::All`] on every workspace, a
    /// labelled group each. The currently-focused window starts
    /// highlighted so a quick toggle-then-confirm is a no-op.
    ///
    /// No-op when there is no focused monitor, or no windows to show.
    pub fn peek_toggle(&mut self, scope: PeekScope) -> Result<()> {
        if crate::ui::peek::is_open() {
            crate::ui::peek::dismiss();
            return Ok(());
        }
        let Some(focused_mid) = self.focused_monitor.clone() else {
            return Ok(());
        };
        let Some(monitor) = self.monitors.get(&focused_mid) else {
            return Ok(());
        };
        let focused_ws = self.focused_workspace_id();

        let groups = self
            .workspaces
            .iter()
            .filter(|(id, _)| scope == PeekScope::All || Some(**id) == focused_ws)
            .map(|(id, ws)| crate::ui::peek::PeekGroup {
                label: (scope == PeekScope::All).then(|| match &ws.name {
                    Some(name) => format!("{} {name}", id.0),
                    None => id.0.to_string(),
                }),
                // Titles come from the cached `ManagedWindow`s, which
                // can't fail for a window that died mid-pick. Minimised
                // windows have left the layout but not the workspace;
                // they follow the laid-out ones.
                sources: {
                    let mut ids = ws.all_windows();
                    let mut away: Vec<WindowId> = self
                        .windows
                        .iter()
                        .filter(|(w, mw)| mw.workspace == *id && !ids.contains(w))
                        .map(|(w, _)| *w)
                        .collect();
                    away.sort_by_key(|w| w.0);
                    ids.extend(away);
                    ids
                }
                .into_iter()
                .map(|wid| crate::ui::peek::PeekSource {
                    window_id: wid,
                    source_hwnd: wid.0,
                    title: self
                        .windows
                        .get(&wid)
                        .map(|mw| mw.title.clone())
                        .unwrap_or_default(),
                })
                .collect(),
            })
            .collect();

        crate::ui::peek::open(
            crate::ui::peek::PeekMonitor {
                bounds: monitor.info.bounds,
                dpi: monitor.info.dpi,
            },
            groups,
            self.focused_window,
        );
        Ok(())
    }

    /// Commit the current peek selection: focus the highlighted
    /// window and close the picker. A window on a hidden workspace
    /// brings its workspace to the focused monitor; a minimised one is
    /// restored. No-op when peek isn't open.
    pub fn peek_confirm(&mut self) -> Result<()> {
        let Some(target) = crate::ui::peek::confirm() else {
            return Ok(());
        };
        let result = self.focus_peeked(target);
        // Peek kept the border hidden until the pick had focus.
        dwmend_platform::focus_border::set_suppressed(false);
        result
    }

    fn focus_peeked(&mut self, target: WindowId) -> Result<()> {
        // The window may have died between the picker opening and
        // the user confirming (rare but possible).
        let Some(ws_id) = self.workspace_of_window(target) else {
            return Ok(());
        };
        let visible = self.workspaces.get_mut(&ws_id).is_some_and(|ws| {
            ws.tree.focus(target);
            ws.is_visible()
        });
        if !visible {
            self.switch_workspace(ws_id)?;
        } else if self.windows.get(&target).is_some_and(|mw| mw.hidden_by_us) {
            // A stack member behind another: retiling with it focused
            // shows it.
            self.retile_workspace(ws_id)?;
        }
        let win = dwmend_platform::window::Window(target.0);
        if win.is_minimized()
            && let Err(e) = win.restore()
        {
            tracing::warn!(error = %e, hwnd = format!("{:#x}", target.0), "peek_confirm: restore failed");
        }
        self.focus_window(target);
        Ok(())
    }
}

/// What the user did to a tiled window, judged by where its visible frame
/// ended up compared with its tile.
#[derive(Debug, PartialEq, Eq)]
enum Drag {
    /// Same size, somewhere else: a drag by the title bar.
    Moved,
    /// Dragged edges, at most one per axis (a side or a corner), with where
    /// each ended up.
    Edges(Vec<(Direction, i32)>),
    /// Unchanged, or reshaped some other way, e.g. snapped to half the
    /// screen.
    Other,
}

/// Slack for rounding and DPI scaling when comparing a frame to its tile.
const DRAG_SLACK: i32 = 4;

fn classify_drag(tile: Rect, now: Rect) -> Drag {
    let moved = |a: i32, b: i32| (a - b).abs() > DRAG_SLACK;
    if !moved(tile.w, now.w) && !moved(tile.h, now.h) {
        return if moved(tile.x, now.x) || moved(tile.y, now.y) {
            Drag::Moved
        } else {
            Drag::Other
        };
    }
    let left = moved(tile.left(), now.left());
    let right = moved(tile.right(), now.right());
    let top = moved(tile.top(), now.top());
    let bottom = moved(tile.bottom(), now.bottom());
    if (left && right) || (top && bottom) {
        return Drag::Other;
    }
    let edges = [
        (left, Direction::Left, now.left()),
        (right, Direction::Right, now.right()),
        (top, Direction::Up, now.top()),
        (bottom, Direction::Down, now.bottom()),
    ];
    Drag::Edges(
        edges
            .into_iter()
            .filter(|(dragged, ..)| *dragged)
            .map(|(_, edge, coord)| (edge, coord))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const TILE: Rect = Rect::new(8, 36, 948, 1036);

    #[test]
    fn a_title_bar_drag_is_a_move() {
        assert_eq!(
            classify_drag(TILE, Rect::new(900, 300, 948, 1036)),
            Drag::Moved
        );
        // Within the slack, it's where it was.
        assert_eq!(
            classify_drag(TILE, Rect::new(10, 34, 947, 1037)),
            Drag::Other
        );
    }

    #[test]
    fn an_edge_or_corner_drag_reports_the_dragged_edges() {
        let right = Rect::from_ltrb(TILE.left(), TILE.top(), 1200, TILE.bottom());
        assert_eq!(
            classify_drag(TILE, right),
            Drag::Edges(vec![(Direction::Right, 1200)])
        );
        let top_left = Rect::from_ltrb(300, 400, TILE.right(), TILE.bottom());
        assert_eq!(
            classify_drag(TILE, top_left),
            Drag::Edges(vec![(Direction::Left, 300), (Direction::Up, 400)])
        );
    }

    #[test]
    fn a_snap_that_moves_opposite_edges_is_neither() {
        // Win+Right: the window moves to the other half at another size.
        let snapped = Rect::new(1928, 0, 1912, 1080);
        assert_eq!(classify_drag(TILE, snapped), Drag::Other);
    }
}
