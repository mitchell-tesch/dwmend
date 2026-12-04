//! A managed window's lightweight record in the global window map, plus the
//! rules for interpreting show/hide events about it.

use crate::ids::{WindowId, WorkspaceId};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Per-window state DWMend keeps independent of the BSP tree, including the
/// owning workspace and floating/fullscreen overrides.
///
/// `id`, `class`, and `exe_name` are cached at manage time so future
/// features (rule re-evaluation, debug printing, IPC) can read them without
/// going back to Win32 — which can fail if the window has since died.
#[derive(Debug, Clone)]
pub struct ManagedWindow {
    pub id: WindowId,
    pub workspace: WorkspaceId,
    pub mode: WindowMode,
    pub title: String,
    pub class: String,
    pub exe_name: String,
    /// Set when DWMend has hidden the window via `ShowWindowAsync(SW_HIDE)` so
    /// we know to restore it on shutdown.
    pub hidden_by_us: bool,
    /// Shows (`true`) and hides (`false`) DWMend issued whose show/hide
    /// events haven't arrived yet, oldest first, with when each was issued.
    /// `ShowWindowAsync` completes on the app's own thread, so these events
    /// arrive after DWMend may already have changed its mind; see
    /// [`ManagedWindow::take_echo`].
    pub pending_echoes: VecDeque<(bool, Instant)>,
    /// When DWMend started managing the window. Title changes shortly after
    /// this re-run the rules, for apps that set their title late.
    pub admitted_at: Instant,
    /// A `[[rules]]` entry has already matched this window.
    pub rule_matched: bool,
    /// Whether the window is full screen, and who made it so.
    pub fullscreen: Fullscreen,
}

/// A full-screen window keeps its tile or float slot, but the layout doesn't
/// position it, and the bar and focus border get out of its way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fullscreen {
    #[default]
    No,
    /// The app made it full screen (F11, a video, a borderless game).
    /// DWMend leaves its geometry alone until the app ends it.
    App,
    /// `toggle_fullscreen` made it cover its monitor.
    Toggled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowMode {
    /// Participates in the BSP tree.
    Tiled,
    /// Free-floating with explicit position.
    Floating,
}

/// How long to wait for the event of our own show/hide before assuming it was
/// lost (a hung app may never process it).
pub const VISIBILITY_ECHO_TIMEOUT: Duration = Duration::from_secs(5);

/// Most unanswered shows/hides remembered per window.
const MAX_PENDING_ECHOES: usize = 8;

impl ManagedWindow {
    /// Record a show (`true`) or hide DWMend is about to issue, so its event
    /// is recognised when it arrives.
    pub fn expect_echo(&mut self, shown: bool, now: Instant) {
        self.drop_expired_echoes(now);
        if self.pending_echoes.len() == MAX_PENDING_ECHOES {
            self.pending_echoes.pop_front();
        }
        self.pending_echoes.push_back((shown, now));
    }

    /// Whether a show (`true`) or hide event is the echo of one of DWMend's
    /// own operations. If so, it's consumed together with any older ones
    /// that produced no event (showing a window that's already visible, for
    /// instance). Events arrive in the order the app processed the calls, so
    /// a show/hide/show burst is matched one event at a time.
    pub fn take_echo(&mut self, shown: bool, now: Instant) -> bool {
        self.drop_expired_echoes(now);
        match self.pending_echoes.iter().position(|&(s, _)| s == shown) {
            Some(i) => {
                self.pending_echoes.drain(..=i);
                true
            }
            None => false,
        }
    }

    fn drop_expired_echoes(&mut self, now: Instant) {
        while self
            .pending_echoes
            .front()
            .is_some_and(|&(_, at)| now.saturating_duration_since(at) >= VISIBILITY_ECHO_TIMEOUT)
        {
            self.pending_echoes.pop_front();
        }
    }
}

/// What a show event for a managed window means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShownEvent {
    /// The echo of DWMend's own show.
    OwnShow,
    /// The window is meant to be visible and the app (re)showed it, e.g.
    /// restoring from the tray. Make sure it's in the layout.
    AppShow,
    /// The window is no longer visible by the time the event is handled, so
    /// whatever showed it has been undone. Ignore it.
    Stale,
    /// An app brought forward a window DWMend is keeping hidden, e.g. a
    /// browser on another workspace opening a clicked link.
    Activation,
}

/// Interpret a show event: whether it echoes our own show (see
/// [`ManagedWindow::take_echo`]), and the window's state when it's handled.
pub fn classify_shown(own_echo: bool, hidden_by_us: bool, visible_now: bool) -> ShownEvent {
    match (own_echo, hidden_by_us, visible_now) {
        (true, _, _) => ShownEvent::OwnShow,
        (false, _, false) => ShownEvent::Stale,
        (false, false, true) => ShownEvent::AppShow,
        (false, true, true) => ShownEvent::Activation,
    }
}

/// What a hide event for a managed window means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HiddenEvent {
    /// DWMend hid the window (this is the echo, or the window is one DWMend
    /// keeps hidden anyway). Nothing to do.
    OwnHide,
    /// The window is visible again by the time the event is handled. Ignore
    /// it, or the window would leave the layout while still on screen.
    Stale,
    /// The app hid its own window (typically minimise-to-tray); take it out
    /// of the layout.
    AppHide,
}

/// Interpret a hide event: whether it echoes our own hide (see
/// [`ManagedWindow::take_echo`]), and the window's state when it's handled.
pub fn classify_hidden(own_echo: bool, hidden_by_us: bool, visible_now: bool) -> HiddenEvent {
    match (own_echo || hidden_by_us, visible_now) {
        (true, _) => HiddenEvent::OwnHide,
        (false, true) => HiddenEvent::Stale,
        (false, false) => HiddenEvent::AppHide,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn managed(hidden_by_us: bool) -> ManagedWindow {
        ManagedWindow {
            id: WindowId(1),
            workspace: WorkspaceId(1),
            mode: WindowMode::Tiled,
            title: String::new(),
            class: String::new(),
            exe_name: String::new(),
            hidden_by_us,
            pending_echoes: VecDeque::new(),
            admitted_at: Instant::now(),
            rule_matched: false,
            fullscreen: Fullscreen::No,
        }
    }

    #[test]
    fn show_echo_of_our_own_show() {
        assert_eq!(classify_shown(true, false, true), ShownEvent::OwnShow);
    }

    #[test]
    fn app_reshowing_a_visible_workspace_window() {
        assert_eq!(classify_shown(false, false, true), ShownEvent::AppShow);
    }

    #[test]
    fn show_of_a_window_no_longer_visible_is_stale() {
        assert_eq!(classify_shown(false, false, false), ShownEvent::Stale);
        assert_eq!(classify_shown(false, true, false), ShownEvent::Stale);
    }

    #[test]
    fn show_of_a_hidden_window_is_an_activation() {
        assert_eq!(classify_shown(false, true, true), ShownEvent::Activation);
    }

    #[test]
    fn hide_echo_of_our_own_hide() {
        assert_eq!(classify_hidden(true, true, false), HiddenEvent::OwnHide);
    }

    #[test]
    fn hide_of_a_window_visible_again_is_stale() {
        assert_eq!(classify_hidden(false, false, true), HiddenEvent::Stale);
    }

    #[test]
    fn app_hiding_its_own_window() {
        assert_eq!(classify_hidden(false, false, false), HiddenEvent::AppHide);
    }

    #[test]
    fn show_hide_show_burst_is_matched_event_by_event() {
        // Alt+2, Alt+1, Alt+2 before the app handles the first show: the
        // hide event must not read as the app minimising to the tray.
        let now = Instant::now();
        let mut mw = managed(false);
        for shown in [true, false, true] {
            mw.expect_echo(shown, now);
        }
        assert_eq!(
            classify_shown(mw.take_echo(true, now), false, true),
            ShownEvent::OwnShow
        );
        assert_eq!(
            classify_hidden(mw.take_echo(false, now), false, false),
            HiddenEvent::OwnHide
        );
        assert_eq!(
            classify_shown(mw.take_echo(true, now), false, true),
            ShownEvent::OwnShow
        );
        assert!(mw.pending_echoes.is_empty());
    }

    #[test]
    fn hide_show_hide_burst_is_not_an_activation() {
        let now = Instant::now();
        let mut mw = managed(true);
        for shown in [false, true, false] {
            mw.expect_echo(shown, now);
        }
        assert_eq!(
            classify_hidden(mw.take_echo(false, now), true, false),
            HiddenEvent::OwnHide
        );
        assert_eq!(
            classify_shown(mw.take_echo(true, now), true, true),
            ShownEvent::OwnShow
        );
        assert_eq!(
            classify_hidden(mw.take_echo(false, now), true, false),
            HiddenEvent::OwnHide
        );
    }

    #[test]
    fn echo_skips_operations_that_produced_no_event() {
        // A hide of an already hidden window sends no event; the show after
        // it does.
        let now = Instant::now();
        let mut mw = managed(false);
        mw.expect_echo(false, now);
        mw.expect_echo(true, now);
        assert!(mw.take_echo(true, now));
        assert!(mw.pending_echoes.is_empty());
    }

    #[test]
    fn pending_echoes_expire() {
        let start = Instant::now();
        let mut mw = managed(true);
        mw.expect_echo(false, start);
        assert!(!mw.take_echo(false, start + VISIBILITY_ECHO_TIMEOUT));
    }
}
