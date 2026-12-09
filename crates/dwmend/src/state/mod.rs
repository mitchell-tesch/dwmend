//! `WindowManager` — central state and the only thing under the global mutex.
//!
//! All mutating ops live here. Each op:
//! 1. Updates the in-memory state tree.
//! 2. Computes the affected workspaces' target positions.
//! 3. Calls `defer_pos::apply_positions` exactly once per workspace pass.
//!
//! Threading note: the only thread that calls these methods is the main
//! event-loop thread holding the `Mutex<WindowManager>`. All hooks and
//! workers send messages onto channels; the loop drains them serially.
//!
//! The big public surface (focus / move / resize, workspace switching,
//! monitor topology, retile) lives in submodules — each adds its own
//! `impl WindowManager` block:
//! * [`commands`] — intra-workspace commands
//! * [`fullscreen`] — full-screen windows, and the bar/border around them
//! * [`workspaces`] — multi-workspace operations
//! * [`monitors`] — monitor focus and `reconcile_monitors`
//! * [`retile`] — layout application + shutdown helpers

mod commands;
mod fullscreen;
mod monitors;
mod retile;
mod visibility;
mod workspaces;

use crate::ids::{MonitorId, WindowId, WorkspaceId};
use crate::monitor::Monitor;
use crate::window::{Fullscreen, ManagedWindow, WindowMode};
use crate::workspace::Workspace;
use color_eyre::Result;
use color_eyre::eyre::eyre;
use dwmend_platform::Rect;
use dwmend_platform::monitor::MonitorInfo;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::time::Instant;

/// Where a window lands when it starts floating but its own rect can't be read.
const FALLBACK_FLOAT_RECT: Rect = Rect::new(100, 100, 800, 600);

/// The bar's tags for a window's state, after its title, e.g. `floating`.
fn window_state_tags(mw: &ManagedWindow) -> String {
    let mut tags = Vec::new();
    if mw.fullscreen != Fullscreen::No {
        tags.push("full screen");
    } else if dwmend_platform::window::Window(mw.id.0).is_maximized() {
        tags.push("maximised");
    }
    if mw.mode == WindowMode::Floating {
        tags.push("floating");
    }
    tags.join("  ")
}

/// What to do when the user asks to switch to a workspace that is already
/// visible on another monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlreadyVisibleBehaviour {
    /// Move focus to the other monitor.
    FocusOtherMonitor,
    /// Swap the two workspaces between the monitors.
    Swap,
}

/// What to do when an app brings forward a window that lives on a hidden
/// workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HiddenActivationBehaviour {
    /// Bring the window's workspace to the focused monitor.
    #[default]
    Switch,
    /// Move the window onto the focused workspace.
    MoveHere,
}

/// A window about to be managed, as `admit` found it.
#[derive(Debug, Clone)]
pub struct NewWindow {
    pub id: WindowId,
    pub title: String,
    pub class: String,
    pub exe_name: String,
    /// `Floating` when a `float` rule matched.
    pub mode: WindowMode,
    /// A `[[rules]]` entry matched while admitting the window.
    pub rule_matched: bool,
}

/// Outer gaps + inner gap.
#[derive(Debug, Clone, Copy, Default)]
pub struct Gaps {
    pub inner: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

pub struct WindowManager {
    pub monitors: BTreeMap<MonitorId, Monitor>,
    pub workspaces: BTreeMap<WorkspaceId, Workspace>,
    pub windows: HashMap<WindowId, ManagedWindow>,
    pub focused_monitor: Option<MonitorId>,
    pub focused_window: Option<WindowId>,
    pub gaps: Gaps,
    pub on_already_visible: AlreadyVisibleBehaviour,
    pub on_hidden_activation: HiddenActivationBehaviour,
    pub paused: bool,
    /// Workspaces waiting for a retile while a scan admits many windows at
    /// once (see [`Self::defer_retiles`]); `None` when retiles run at once.
    deferred_retiles: Option<BTreeSet<WorkspaceId>>,
    /// Write the crash-recovery snapshot before hiding a window it doesn't
    /// list yet (see [`Self::record_before_hiding`]). Off until the daemon
    /// has dealt with the previous session's snapshot, and in tests.
    pub snapshot_ahead: bool,
    /// The windows the snapshot on disk lists, sorted.
    recorded_hidden: Vec<isize>,
    /// A write ahead of a hide has failed and the user has been warned, so
    /// later failures are only logged.
    snapshot_failure_shown: bool,
    /// Windows that flashed for attention and haven't been focused since
    /// (see [`Self::window_flashed`]).
    attention: BTreeSet<WindowId>,
    /// The focused window's icon for the bar, as `(window, HICON)`, so it's
    /// only asked for when focus moves.
    focused_icon: std::cell::Cell<(WindowId, isize)>,
}

impl WindowManager {
    pub fn new(
        monitor_infos: Vec<MonitorInfo>,
        workspace_count: u32,
        gaps: Gaps,
        on_already_visible: AlreadyVisibleBehaviour,
    ) -> Result<Self> {
        if monitor_infos.is_empty() {
            return Err(eyre!("no monitors detected — DWMend cannot start"));
        }

        let mut workspaces = BTreeMap::new();
        for i in 1..=workspace_count {
            workspaces.insert(WorkspaceId(i), Workspace::new(WorkspaceId(i)));
        }

        let mut monitors = BTreeMap::new();
        // Assign the first N workspaces 1..=N to monitors in OS order.
        for (i, info) in monitor_infos.into_iter().enumerate() {
            let ws_id = WorkspaceId((i as u32) + 1);
            // If we only have e.g. 3 monitors but 10 workspaces, monitors get
            // ws 1, 2, 3 visible; the rest stay hidden in the pool. If there
            // are MORE monitors than workspaces, extras share by reusing the
            // last available workspace (rare edge case).
            let ws_id = if workspaces.contains_key(&ws_id) {
                ws_id
            } else {
                WorkspaceId(workspace_count.max(1))
            };

            let m = Monitor::new(info, ws_id);
            if let Some(ws) = workspaces.get_mut(&ws_id) {
                ws.active_monitor = Some(m.id.clone());
                ws.last_seen_monitor = Some(m.id.0.clone());
            }
            monitors.insert(m.id.clone(), m);
        }

        let focused = monitors
            .values()
            // Prefer the OS-designated primary so the daemon's notion of
            // "focused" matches what the user is actually looking at.
            .find(|m| m.info.primary)
            .map(|m| m.id.clone())
            .or_else(|| monitors.keys().next().cloned());
        Ok(Self {
            monitors,
            workspaces,
            windows: HashMap::new(),
            focused_monitor: focused,
            focused_window: None,
            gaps,
            on_already_visible,
            on_hidden_activation: HiddenActivationBehaviour::default(),
            paused: false,
            deferred_retiles: None,
            snapshot_ahead: false,
            recorded_hidden: Vec::new(),
            snapshot_failure_shown: false,
            attention: BTreeSet::new(),
            focused_icon: std::cell::Cell::new((WindowId(0), 0)),
        })
    }

    // ---- queries ---------------------------------------------------------

    pub fn focused_workspace_id(&self) -> Option<WorkspaceId> {
        let m = self.monitors.get(self.focused_monitor.as_ref()?)?;
        Some(m.current_workspace)
    }

    pub fn workspace_of_window(&self, w: WindowId) -> Option<WorkspaceId> {
        self.windows.get(&w).map(|mw| mw.workspace)
    }

    pub(super) fn monitor_of_workspace(&self, ws: WorkspaceId) -> Option<MonitorId> {
        self.workspaces.get(&ws)?.active_monitor.clone()
    }

    /// Bind `ws` to `mid` and record the binding on the workspace's
    /// `last_seen_monitor` for monitor-affinity on re-plug. Use this in
    /// place of writing `ws.active_monitor = Some(...)` directly so the
    /// affinity cache never drifts.
    pub(super) fn bind_workspace_to_monitor(&mut self, ws: WorkspaceId, mid: &MonitorId) {
        if let Some(w) = self.workspaces.get_mut(&ws) {
            w.active_monitor = Some(mid.clone());
            w.last_seen_monitor = Some(mid.0.clone());
        }
    }

    /// Move the focus border to where the focused window is now, e.g. after
    /// the user dragged or resized it by hand.
    pub fn refresh_focus_border(&self) {
        if self.paused {
            return;
        }
        if let Some(focused) = self.focused_window {
            self.show_border_around(focused);
        }
    }

    /// Put the focus border around `id`'s visible frame, or hide it if the
    /// window is full screen (the border would cover its edges) or its
    /// rect can't be read.
    pub(super) fn show_border_around(&self, id: WindowId) {
        let fullscreen = self
            .windows
            .get(&id)
            .is_some_and(|mw| mw.fullscreen != Fullscreen::No);
        // The *visual* bounds exclude the invisible DWM shadow / resize
        // margins, so the frame is symmetric on all sides.
        match dwmend_platform::window::Window(id.0).visual_rect() {
            Ok(r) if !fullscreen => dwmend_platform::focus_border::show_around(r),
            _ => dwmend_platform::focus_border::hide(),
        }
    }

    /// Update the focused-window highlight. Either side may be `None`
    /// (e.g. at startup, when nothing was focused yet).
    ///
    /// The highlight is the thick rounded overlay frame; we deliberately do
    /// NOT also recolor the OS's 1 px DWM border accent, because the two
    /// visibly stack and look heavy. The overlay uses the configured
    /// `focused_border_color`; the OS draws its default thin frame inside,
    /// matching every other Windows app.
    pub(super) fn apply_focus_borders(&self, new_focus: Option<WindowId>) {
        // While paused the user arranges windows by hand and DWMend gets no
        // geometry events, so a border would quickly go stale.
        if self.paused {
            dwmend_platform::focus_border::hide();
            return;
        }
        let prev = self.focused_window;
        if prev == new_focus {
            return;
        }
        match new_focus {
            Some(id) => self.show_border_around(id),
            None => {
                dwmend_platform::focus_border::hide();
                // Nothing managed should be focused now — move OS
                // foreground off the previously-focused window (which is
                // usually about to be / already cloaked) so it stops
                // receiving keystrokes. Skipped when there was no previous
                // focus either: no work to do.
                if prev.is_some() {
                    dwmend_platform::focus_sink::take_focus();
                }
            }
        }
    }

    /// Publish a fresh per-monitor snapshot to every status bar. Called
    /// after any state mutation that changes the visible workspace set,
    /// focused window title, or pause state.
    pub fn publish_bar_state(&self) {
        // Pre-compute which workspaces are visible anywhere — bar shows that
        // hint as an outline so users know "ws 3 is open on the other display".
        let visible_anywhere: std::collections::HashSet<WorkspaceId> = self
            .workspaces
            .iter()
            .filter_map(|(id, ws)| ws.is_visible().then_some(*id))
            .collect();
        let has_windows: std::collections::HashSet<WorkspaceId> =
            self.windows.values().map(|mw| mw.workspace).collect();
        let focused = self.focused_window.and_then(|w| self.windows.get(&w));
        let focused_title = focused
            .map(|mw| {
                // If this window is in a stack, append a `[pos/total]`
                // indicator so the user can see which member they're on
                // (and that the tile is even a stack at all).
                let stack_marker = self
                    .workspaces
                    .get(&mw.workspace)
                    .and_then(|ws| ws.tree.stack_position(mw.id))
                    .map(|(pos, total)| format!(" [{}/{}]", pos + 1, total))
                    .unwrap_or_default();
                format!("{}{}", mw.title, stack_marker)
            })
            .unwrap_or_default();
        let focused_tags = focused.map(window_state_tags).unwrap_or_default();
        let focused_icon = focused.map_or(0, |mw| self.icon_of(mw.id));
        let attention = self.attention_workspaces();
        let right_label = self.paused.then(|| "PAUSED".to_string());

        for monitor in self.monitors.values() {
            let mut ws_states: Vec<crate::ui::bar::WorkspaceState> = self
                .workspaces
                .iter()
                .map(|(ws_id, ws)| crate::ui::bar::WorkspaceState {
                    id: ws_id.0,
                    name: ws.name.clone(),
                    is_active: monitor.current_workspace == *ws_id,
                    is_visible: visible_anywhere.contains(ws_id),
                    has_windows: has_windows.contains(ws_id),
                    // Only while hidden: a shown window's taskbar button
                    // flashes for it.
                    attention: !visible_anywhere.contains(ws_id) && attention.contains(ws_id),
                })
                .collect();
            ws_states.sort_by_key(|w| w.id);
            let layout = self
                .workspaces
                .get(&monitor.current_workspace)
                .map_or(crate::workspace::WorkspaceLayout::Dwindle, |ws| ws.layout());

            crate::ui::bar::update(
                &monitor.id.0,
                crate::ui::bar::BarSnapshot {
                    workspaces: ws_states,
                    layout,
                    focused_title: focused_title.clone(),
                    focused_tags: focused_tags.clone(),
                    focused_icon,
                    right_label: right_label.clone(),
                },
            );
        }

        // Tell the toast subsystem which monitor to drop default-routed
        // toasts on. Done here (rather than inside every focus mutator)
        // because every focus change funnels through publish_bar_state
        // anyway, so this single line covers all paths without
        // duplicating the lookup.
        if let Some(mid) = &self.focused_monitor {
            crate::ui::toast::set_default_monitor(mid.0.clone());
        }

        // IPC subscribers follow the same refreshes.
        crate::broadcast::publish(self);
    }

    /// `id`'s icon for the bar, asked for only when the focused window
    /// changes (it's a cross-process message with a timeout). The handle
    /// belongs to the app.
    fn icon_of(&self, id: WindowId) -> isize {
        let (cached_id, icon) = self.focused_icon.get();
        if cached_id == id {
            return icon;
        }
        let icon = dwmend_platform::window::Window(id.0).icon().unwrap_or(0);
        self.focused_icon.set((id, icon));
        icon
    }

    // ---- manage / unmanage ----------------------------------------------

    /// Add a previously-unmanaged window to a workspace.
    ///
    /// Placement rules:
    /// * If the window already lives on a known monitor, it joins the
    ///   workspace currently visible on that monitor. This avoids the
    ///   "every window jumps to one display at startup" bug.
    /// * Otherwise it falls back to the focused workspace.
    pub fn manage(&mut self, new: NewWindow) -> Result<()> {
        if self.windows.contains_key(&new.id) {
            return Ok(()); // already managed
        }
        let ws_id = self.default_admit_workspace(new.id)?;
        self.manage_on(new, ws_id, true)
    }

    /// Admit a window onto a *specific* workspace without taking the
    /// user's focus along with it.
    ///
    /// Used by `[[rules]]` with `action = "workspace"`: a rule-routed app
    /// should land on its assigned workspace silently, leaving the user on
    /// whatever workspace they were already using. If the target workspace
    /// is hidden, the window is hidden too (`SW_HIDE`); if it's visible on
    /// another monitor, the window appears there but focus stays put.
    ///
    /// When the target workspace is already the focused one, we delegate
    /// to the standard focus-stealing path so behaviour matches an
    /// unrouted admit on the same workspace (no surprise "didn't focus
    /// even though I'm right here").
    pub fn manage_routed(&mut self, new: NewWindow, target: WorkspaceId) -> Result<()> {
        if self.windows.contains_key(&new.id) {
            return Ok(());
        }
        if !self.workspaces.contains_key(&target) {
            return Err(eyre!(
                "rule routed window to workspace {} which does not exist",
                target.0
            ));
        }
        let take_focus = self.focused_workspace_id() == Some(target);
        self.manage_on(new, target, take_focus)
    }

    /// Decide the workspace a freshly-admitted window should land on when
    /// no `[[rules]]` override is in play.
    fn default_admit_workspace(&self, id: WindowId) -> Result<WorkspaceId> {
        let win = dwmend_platform::window::Window(id.0);
        let host_monitor = win
            .rect()
            .ok()
            .and_then(|r| self.monitor_at_point(r.center_x(), r.center_y()));
        // Fallback chain: host monitor → primary monitor → focused.
        // "Primary then focused" matters when the focused monitor is a smaller
        // secondary display — we want orphan windows on the user's main screen,
        // not piling onto whatever the BTreeMap happened to put first.
        host_monitor
            .as_ref()
            .and_then(|mid| self.monitors.get(mid).map(|m| m.current_workspace))
            .or_else(|| {
                self.monitors
                    .values()
                    .find(|m| m.info.primary)
                    .map(|m| m.current_workspace)
            })
            .or_else(|| self.focused_workspace_id())
            .ok_or_else(|| eyre!("no workspace available to host new window"))
    }

    /// Insert a managed-window record on `ws_id`.
    ///
    /// `take_focus = true` keeps the long-standing behaviour of focusing
    /// the new window (used by every default admit). `take_focus = false`
    /// is the rule-routing path: insert silently, hide the window if the
    /// target workspace is currently in the pool, and leave the focus
    /// pointers alone so the user doesn't yo-yo between workspaces every
    /// time a routed app launches.
    ///
    /// Floating windows (a `float` rule matched) go straight into the
    /// floating list at the size and position the app chose, so the tiles
    /// around them never reflow.
    fn manage_on(&mut self, new: NewWindow, ws_id: WorkspaceId, take_focus: bool) -> Result<()> {
        let id = new.id;
        let win = dwmend_platform::window::Window(id.0);

        tracing::debug!(
            hwnd = %format!("{:#x}", id.0),
            exe = %new.exe_name,
            class = %new.class,
            title = %new.title,
            workspace = ws_id.0,
            mode = ?new.mode,
            take_focus,
            "managing window"
        );

        // Always disable transitions on first encounter — the smoothness lever.
        let _ = win.disable_transitions();
        // Read the app's own geometry before anything moves the window. Like
        // every layout rect, a floating window's is its visible frame.
        let app_rect = win.visual_rect().ok();

        self.windows.insert(
            id,
            ManagedWindow {
                id,
                workspace: ws_id,
                mode: new.mode,
                title: new.title,
                class: new.class,
                exe_name: new.exe_name,
                hidden_by_us: false,
                pending_echoes: VecDeque::new(),
                admitted_at: Instant::now(),
                rule_matched: new.rule_matched,
                // A borderless game or a player that opens full screen keeps
                // its size; it still gets a slot for when it leaves.
                fullscreen: if win.is_fullscreen() {
                    Fullscreen::App
                } else {
                    Fullscreen::No
                },
            },
        );

        // If we're routing to a hidden workspace, hide the HWND so it
        // doesn't keep showing on whatever monitor the OS placed it on.
        if !self.workspaces.get(&ws_id).is_some_and(|w| w.is_visible()) {
            self.hide_managed(id);
        }

        match new.mode {
            WindowMode::Tiled => {
                let area = self.layout_area_for(ws_id);
                if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                    ws.tree.insert(id, area);
                }
            }
            WindowMode::Floating => {
                let rect = app_rect.unwrap_or(FALLBACK_FLOAT_RECT);
                let rect = match self.workspace_work_area(ws_id) {
                    Some(area) => rect.place_within(area),
                    None => rect,
                };
                if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                    ws.floating.push((id, rect));
                }
            }
        }

        if take_focus {
            self.apply_focus_borders(Some(id));
            self.focused_window = Some(id);
        }
        self.retile_workspace(ws_id)
    }

    /// Return the MonitorId whose `bounds` contains the given point, or `None`.
    fn monitor_at_point(&self, x: i32, y: i32) -> Option<MonitorId> {
        self.monitors
            .iter()
            .find(|(_, m)| m.info.bounds.contains(x, y))
            .map(|(id, _)| id.clone())
    }

    /// Drop a window from state and re-tile its workspace.
    pub fn unmanage(&mut self, id: WindowId) -> Result<()> {
        let Some(mw) = self.windows.remove(&id) else {
            return Ok(());
        };
        self.attention.remove(&id);
        // Give back a live window DWMend hid (say an `ignore` rule matched it
        // late). Untracked, it would otherwise stay hidden for good, with no
        // taskbar button and nothing left to restore it.
        let win = dwmend_platform::window::Window(id.0);
        if mw.hidden_by_us && win.is_alive() {
            let _ = win.show();
        }
        let ws_id = mw.workspace;
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.tree.remove(id);
            ws.floating.retain(|(w, _)| *w != id);
        }
        if self.focused_window == Some(id) {
            // Move focus to whatever the BSP tree now thinks is focused.
            self.focused_window = self.workspaces.get(&ws_id).and_then(|ws| ws.tree.focused());
        }
        self.retile_workspace(ws_id)
    }

    /// Soft removal: take `id` out of its workspace's BSP tree (and floating
    /// list) and retile, but **keep it in `self.windows`** so a subsequent
    /// Show / Restore / Uncloak event can re-insert it via
    /// [`soft_restore`](Self::soft_restore).
    ///
    /// Used when an app hides or cloaks itself — e.g. tray-minimise from
    /// Spotify, Teams, Slack, Discord. Without this the BSP slot stays
    /// reserved and the workspace shows a blank rectangle where the app
    /// used to be.
    ///
    /// If the removed window held focus, actively transfers it to the
    /// next BSP-focused window on the same workspace, or to the focus
    /// sink if none remain. Apps that tray-minimise via DWM cloak can
    /// keep OS foreground unless we explicitly steal it.
    pub fn soft_remove(&mut self, id: WindowId) -> Result<()> {
        let Some(ws_id) = self.workspace_of_window(id) else {
            return Ok(());
        };

        let (was_tiled, was_floating) = match self.workspaces.get(&ws_id) {
            Some(ws) => (
                ws.tree.contains(&id),
                ws.floating.iter().any(|(w, _)| *w == id),
            ),
            None => return Ok(()),
        };
        if !was_tiled && !was_floating {
            return Ok(()); // already removed; nothing to do
        }

        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.tree.remove(id);
            ws.floating.retain(|(w, _)| *w != id);
        }

        // If the removed window held focus, hand it off.
        if self.focused_window == Some(id) {
            let next = self.workspaces.get(&ws_id).and_then(|w| w.tree.focused());
            self.apply_focus_borders(next);
            self.focused_window = next;
            if let Some(w) = next {
                if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                    ws.tree.focus(w);
                }
                // Actively foreground — cloaked apps don't always trigger
                // the OS's automatic next-window focus.
                let _ = dwmend_platform::window::Window(w.0).focus();
            }
            // If next is None, apply_focus_borders(None) already hid the
            // overlay and pushed foreground to the focus sink.
        }

        self.retile_workspace(ws_id)
    }

    /// Inverse of [`soft_remove`](Self::soft_remove): re-insert `id` into
    /// its workspace's layout if it's been removed, then retile. Called on
    /// Restored / Uncloaked / re-Shown events for an already-managed window.
    /// Floating windows go back to the floating list where they reappeared.
    pub fn soft_restore(&mut self, id: WindowId) -> Result<()> {
        let Some((ws_id, mode)) = self.windows.get(&id).map(|mw| (mw.workspace, mw.mode)) else {
            return Ok(());
        };
        if !self.workspaces.contains_key(&ws_id) {
            return Ok(());
        }
        if !self.is_in_layout(id) {
            match mode {
                WindowMode::Tiled => {
                    let area = self.layout_area_for(ws_id);
                    if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                        ws.tree.insert(id, area);
                    }
                }
                WindowMode::Floating => {
                    let rect = dwmend_platform::window::Window(id.0)
                        .visual_rect()
                        .unwrap_or(FALLBACK_FLOAT_RECT);
                    if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                        ws.floating.push((id, rect));
                    }
                }
            }
        }
        self.retile_workspace(ws_id)
    }

    /// Whether `id` currently occupies a tile or floating slot on its
    /// workspace (soft-removed windows don't). An away tile still does.
    pub fn is_in_layout(&self, id: WindowId) -> bool {
        self.workspace_of_window(id)
            .and_then(|ws_id| self.workspaces.get(&ws_id))
            .is_some_and(|ws| ws.tree.contains(&id) || ws.floating.iter().any(|(w, _)| *w == id))
    }

    /// A tiled window went to another virtual desktop (or the user switched
    /// desktops). It keeps its tile, which gives up its space until the
    /// window is back; see [`BspTree::set_away`]. Returns `false` if `id`
    /// isn't a tile here, e.g. a float, which the caller soft-removes
    /// instead (a float keeps its own rect anyway).
    ///
    /// [`BspTree::set_away`]: dwmend_layout::bsp::BspTree::set_away
    pub fn window_left_desktop(&mut self, id: WindowId) -> Result<bool> {
        let Some(ws_id) = self.workspace_of_window(id) else {
            return Ok(false);
        };
        let (newly_away, next) = match self.workspaces.get_mut(&ws_id) {
            Some(ws) if ws.tree.contains(&id) => (ws.tree.set_away(id, true), ws.tree.focused()),
            _ => return Ok(false),
        };
        if !newly_away {
            return Ok(true);
        }
        tracing::debug!(hwnd = format!("{:#x}", id.0), "window left this desktop");
        if self.focused_window == Some(id) {
            match next {
                Some(w) => self.show_border_around(w),
                None => dwmend_platform::focus_border::hide(),
            }
            self.focused_window = next;
            // On a desktop switch Windows activates a window on the new
            // desktop itself. Only a window moved away on its own leaves the
            // foreground behind, so hand it on then.
            if let Some(w) = next
                && dwmend_platform::window::foreground()
                    == Some(dwmend_platform::window::Window(id.0))
            {
                let _ = dwmend_platform::window::Window(w.0).focus();
            }
        }
        self.retile_workspace(ws_id)?;
        Ok(true)
    }

    /// A window that [left the desktop](Self::window_left_desktop) is back:
    /// it takes its old tile again. Returns `false` if it wasn't away.
    pub fn window_back_on_desktop(&mut self, id: WindowId) -> Result<bool> {
        let Some(ws_id) = self.workspace_of_window(id) else {
            return Ok(false);
        };
        let back = self
            .workspaces
            .get_mut(&ws_id)
            .is_some_and(|ws| ws.tree.set_away(id, false));
        if !back {
            return Ok(false);
        }
        tracing::debug!(hwnd = format!("{:#x}", id.0), "window back on this desktop");
        self.keep_tree_focus(ws_id);
        self.retile_workspace(ws_id)?;
        Ok(true)
    }

    /// Point `ws_id`'s tree focus back at the focused window, if it's there.
    /// A stack member coming back from another desktop would otherwise
    /// take the tile from the member the user moved on to, hiding it.
    pub(super) fn keep_tree_focus(&mut self, ws_id: WorkspaceId) {
        if let Some(f) = self.focused_window
            && let Some(ws) = self.workspaces.get_mut(&ws_id)
            && ws.tree.contains(&f)
            && !ws.tree.is_away(&f)
        {
            ws.tree.focus(f);
        }
    }

    /// Whether `id` is a tile that's away on another virtual desktop.
    pub fn is_away(&self, id: WindowId) -> bool {
        self.workspace_of_window(id)
            .and_then(|ws_id| self.workspaces.get(&ws_id))
            .is_some_and(|ws| ws.tree.is_away(&id))
    }

    /// The area a workspace's layout is computed in: its monitor's work
    /// area, or for a hidden workspace the focused monitor's, which is where
    /// it most likely appears next.
    pub(super) fn layout_area_for(&self, ws_id: WorkspaceId) -> Rect {
        self.workspace_work_area(ws_id)
            .or_else(|| {
                let m = self.monitors.get(self.focused_monitor.as_ref()?)?;
                Some(self.monitor_layout_area(m))
            })
            .unwrap_or(Rect::new(0, 0, 1920, 1080))
    }

    // ---- focus -----------------------------------------------------------

    pub fn set_foreground(&mut self, id: WindowId) {
        // Safe with any HWND, including our focus-sink window: the early
        // `windows.get(&id)` lookup guards every mutation, and the sink is
        // never inserted into `self.windows`. So an OS-delivered
        // WinEvent::Foreground for the sink simply no-ops here.
        if let Some(mw) = self.windows.get(&id) {
            // A window we're keeping hidden can't legitimately be foreground:
            // this is a late event from before a workspace switch. (An app
            // bringing such a window forward shows it first, which is handled
            // as an activation.)
            if mw.hidden_by_us {
                return;
            }
            let ws_id = mw.workspace;
            self.apply_focus_borders(Some(id));
            self.focused_window = Some(id);
            // Make sure the focused monitor matches this workspace's monitor
            // so subsequent commands act on the right one.
            if let Some(mid) = self.monitor_of_workspace(ws_id) {
                self.focused_monitor = Some(mid);
            }
            if let Some(ws) = self.workspaces.get_mut(&ws_id) {
                ws.tree.focus(id);
            }
        }
    }

    /// Point DWMend's focus at `id` (border, tree focus, focused monitor) and
    /// give it OS focus.
    pub(super) fn focus_window(&mut self, id: WindowId) {
        let Some(ws_id) = self.workspace_of_window(id) else {
            return;
        };
        if let Some(ws) = self.workspaces.get_mut(&ws_id) {
            ws.tree.focus(id);
        }
        if let Some(mid) = self.monitor_of_workspace(ws_id) {
            self.focused_monitor = Some(mid);
        }
        self.apply_focus_borders(Some(id));
        self.focused_window = Some(id);
        if let Err(e) = dwmend_platform::window::Window(id.0).focus() {
            tracing::debug!(error = %e, hwnd = format!("{:#x}", id.0), "SetForegroundWindow failed");
        }
    }
}

#[cfg(test)]
mod tests {
    //! `WindowManager::new` shape coverage.
    //!
    //! Most state-mutating methods (`manage`, `focus_*`, etc.) call into
    //! `dwmend_platform::window::Window` for Win32 ops on a real `HWND`
    //! — they cannot be exercised in a headless unit test without
    //! refactoring those calls behind a trait. We can, however, freeze
    //! the constructor's deterministic shape: how many workspaces it
    //! creates, which monitor gets which workspace, and where focus
    //! lands. This locks down the most user-visible startup contract.

    use super::*;
    use dwmend_layout::rect::Rect;
    use dwmend_platform::monitor::MonitorInfo;

    fn fake_monitor(idx: u32, primary: bool) -> MonitorInfo {
        MonitorInfo {
            hmonitor: 1000 + idx as isize,
            stable_id: format!("\\\\.\\DISPLAY{idx}|fake-pnp-{idx}"),
            friendly_name: format!("Fake Monitor {idx}"),
            bounds: Rect {
                x: (idx as i32) * 1920,
                y: 0,
                w: 1920,
                h: 1080,
            },
            work_area: Rect {
                x: (idx as i32) * 1920,
                y: 0,
                w: 1920,
                h: 1040,
            },
            dpi: 96,
            primary,
        }
    }

    #[test]
    fn rejects_empty_monitor_list() {
        // The daemon refuses to boot without monitors; surface the
        // failure as Err instead of silently constructing an unusable
        // WM with no displays.
        let r = WindowManager::new(
            Vec::new(),
            5,
            Gaps::default(),
            AlreadyVisibleBehaviour::FocusOtherMonitor,
        );
        assert!(r.is_err());
    }

    #[test]
    fn single_monitor_gets_workspace_one() {
        let wm = WindowManager::new(
            vec![fake_monitor(1, true)],
            5,
            Gaps::default(),
            AlreadyVisibleBehaviour::FocusOtherMonitor,
        )
        .unwrap();
        assert_eq!(wm.monitors.len(), 1);
        assert_eq!(wm.workspaces.len(), 5);
        // The single monitor owns workspace 1.
        let m = wm.monitors.values().next().unwrap();
        assert_eq!(m.current_workspace, WorkspaceId(1));
        // Focus defaults to the only monitor.
        assert_eq!(wm.focused_monitor.as_ref(), Some(&m.id));
        assert!(wm.focused_window.is_none());
    }

    #[test]
    fn focus_lands_on_primary_monitor_not_first() {
        // Two monitors with the second flagged primary: focus should
        // follow the OS's "primary" designation, not iteration order.
        // Documents the behaviour the user actually expects (the WM
        // boots with the cursor monitor active, not the leftmost one).
        let wm = WindowManager::new(
            vec![fake_monitor(1, false), fake_monitor(2, true)],
            5,
            Gaps::default(),
            AlreadyVisibleBehaviour::FocusOtherMonitor,
        )
        .unwrap();
        let primary = wm
            .monitors
            .values()
            .find(|m| m.info.primary)
            .expect("primary present");
        assert_eq!(wm.focused_monitor.as_ref(), Some(&primary.id));
    }

    #[test]
    fn workspaces_assigned_to_monitors_in_os_order() {
        // First N monitors get workspaces 1..=N; remaining workspaces
        // stay in the pool. This is the contract every user-facing
        // behaviour (workspace switching, IPC `state` snapshots) builds
        // on, so any reordering would silently break script-driven
        // workflows.
        let wm = WindowManager::new(
            vec![
                fake_monitor(1, true),
                fake_monitor(2, false),
                fake_monitor(3, false),
            ],
            5,
            Gaps::default(),
            AlreadyVisibleBehaviour::FocusOtherMonitor,
        )
        .unwrap();
        // Monitors are stored in BTreeMap by stable_id; verify each
        // monitor's current_workspace is one of 1..=3 and they are unique.
        let assigned: std::collections::BTreeSet<WorkspaceId> =
            wm.monitors.values().map(|m| m.current_workspace).collect();
        assert_eq!(assigned.len(), 3, "every monitor gets a distinct workspace");
        for ws in &assigned {
            assert!(
                (1..=3).contains(&ws.0),
                "ws {} outside expected range",
                ws.0
            );
        }
    }

    #[test]
    fn fewer_workspaces_than_monitors_extras_share_last_workspace() {
        // Edge case: declared workspace_count is less than monitor count
        // (rare but possible if a user sets workspace_count=1 and plugs
        // in a second monitor). Extras should bind to the last available
        // workspace rather than crashing or skipping the monitor.
        let wm = WindowManager::new(
            vec![fake_monitor(1, true), fake_monitor(2, false)],
            1,
            Gaps::default(),
            AlreadyVisibleBehaviour::FocusOtherMonitor,
        )
        .unwrap();
        assert_eq!(wm.workspaces.len(), 1);
        for m in wm.monitors.values() {
            assert_eq!(m.current_workspace, WorkspaceId(1));
        }
    }

    #[test]
    fn no_focused_window_initially() {
        // Nothing managed yet, so no focused window. Defends against
        // any future "auto-pick first window" change that would steal
        // focus from whatever the user was using before launching DWMend.
        let wm = WindowManager::new(
            vec![fake_monitor(1, true)],
            3,
            Gaps::default(),
            AlreadyVisibleBehaviour::FocusOtherMonitor,
        )
        .unwrap();
        assert!(wm.focused_window.is_none());
        assert!(wm.windows.is_empty());
    }

    #[test]
    fn workspace_of_window_returns_none_for_unmanaged_id() {
        let wm = WindowManager::new(
            vec![fake_monitor(1, true)],
            3,
            Gaps::default(),
            AlreadyVisibleBehaviour::FocusOtherMonitor,
        )
        .unwrap();
        assert!(wm.workspace_of_window(WindowId(0xDEAD_BEEF)).is_none());
    }
}
