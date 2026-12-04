//! Manageability filter — decides which windows DWMend controls.
//!
//! Rule of thumb: be permissive at the style level (visible + has a frame +
//! not owned + not cloaked-by-shell) and let the user's `[[rules]]` block
//! in config carve out exceptions for known-bad apps.

use crate::config::{Rule, RuleAction};
use dwmend_platform::window::Window;
use windows::Win32::UI::WindowsAndMessaging::{
    WS_CAPTION, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_POPUP, WS_THICKFRAME,
};

/// Class names we will never manage even if the user enables an override —
/// these are part of the OS shell itself.
pub const SHELL_CLASS_BLOCKLIST: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TaskListThumbnailWnd",
    "TopLevelWindowForOverflowXamlIsland",
    "Windows.UI.Core.CoreWindow",
    "ApplicationFrameHost", // we manage UWP windows by their content HWND, not host
    "MultitaskingViewFrame",
];

/// Pure-data manageability decision.
///
/// Split out from [`is_manageable`] so the rule logic is unit-testable
/// without a real `HWND`. The wrapper just plumbs Win32-derived values
/// into this function; behaviour is identical for any well-behaved window.
///
/// The audit specifically called this filter out as the
/// "most-dangerous-untested-path" — a regression that admitted
/// `Shell_TrayWnd` or vetoed every browser would render the WM
/// unusable, and previously there was no way to exercise the decision
/// matrix without launching the daemon.
#[allow(clippy::too_many_arguments)]
pub fn is_manageable_inputs(
    alive: bool,
    visible: bool,
    minimized: bool,
    cloaked_by_shell: bool,
    higher_integrity: bool,
    has_owner: bool,
    style: u32,
    ex_style: u32,
    class: &str,
    title: &str,
    exe: &str,
    rules: &[Rule],
) -> bool {
    if !alive {
        return false;
    }
    if !visible {
        return false;
    }
    // Minimized windows live at (-32000, -32000) and have no meaningful
    // monitor affinity. Picking them up at startup leads to the entire
    // minimized set piling onto the focused workspace.
    if minimized {
        return false;
    }
    // Cloaked by shell = on another Virtual Desktop = leave alone.
    if cloaked_by_shell {
        return false;
    }
    // Shell blocklist.
    if SHELL_CLASS_BLOCKLIST
        .iter()
        .any(|c| c.eq_ignore_ascii_case(class))
    {
        return false;
    }
    // Elevated windows can't be moved or hidden by a non-elevated DWMend
    // (User Interface Privilege Isolation), so tiling them would leave a
    // slot they never move into and a window that shows on every workspace.
    if higher_integrity {
        return false;
    }
    // User rules — first match wins. `ignore` vetoes management and
    // `manage` skips the style heuristics below.
    match matching_action(rules, exe, class, title) {
        Some(RuleAction::Ignore) => return false,
        Some(RuleAction::Manage) => return true,
        _ => {}
    }
    // Owned windows (popups, dialogs owned by an app) are app-controlled.
    if has_owner {
        return false;
    }
    // Tool windows are usually palettes / overlays the app expects to manage.
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return false;
    }
    // Windows that don't take activation are usually overlays.
    if (ex_style & WS_EX_NOACTIVATE.0) != 0 {
        return false;
    }
    // Heuristic: we want windows that have either a caption (normal app
    // windows) or look like a top-level popup (some apps draw their own).
    let has_caption = (style & WS_CAPTION.0) != 0;
    let is_popup_topish = (style & WS_POPUP.0) != 0;
    has_caption || is_popup_topish
}

/// Whether a window with this `style` can't be resized: a standard title bar
/// but no sizing border and no maximise button, the shape of installers,
/// wizards and fixed-size utilities. Such windows float, since a tile would
/// stretch or squash them. Apps that draw their own title bar and resize by
/// hit-testing are captionless popups, and Chromium / Electron / WinUI
/// windows keep `WS_THICKFRAME`, so neither matches.
pub fn is_fixed_size(style: u32) -> bool {
    let has_caption = style & WS_CAPTION.0 == WS_CAPTION.0;
    has_caption && style & (WS_THICKFRAME.0 | WS_MAXIMIZEBOX.0) == 0
}

/// What `is_manageable` should consider — keeps the function pure & testable.
pub fn is_manageable(win: Window, rules: &[Rule]) -> bool {
    // Cheap checks first; the process queries below aren't free.
    if !win.is_alive() || !win.is_visible() || win.is_minimized() || win.is_cloaked_by_shell() {
        return false;
    }
    let class = win.class().unwrap_or_default();
    let title = win.title().unwrap_or_default();
    let exe = win.exe_name();
    is_manageable_inputs(
        true,  // alive
        true,  // visible
        false, // minimized
        false, // cloaked_by_shell
        win.has_higher_integrity_than_self(),
        win.owner().is_some(),
        win.style().0,
        win.ex_style().0,
        &class,
        &title,
        &exe,
        rules,
    )
}

/// The action of the first `[[rules]]` entry matching these window properties.
pub fn matching_action(rules: &[Rule], exe: &str, class: &str, title: &str) -> Option<RuleAction> {
    rules
        .iter()
        .find(|rule| rule.matches(exe, class, title))
        .map(|rule| rule.action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Rule, RuleAction};
    use regex::Regex;
    use windows::Win32::UI::WindowsAndMessaging::{
        WS_CAPTION, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
        WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU,
    };

    /// A "normal" window: alive, visible, has caption, not owned, no
    /// blocklist class. The starting point for boundary-condition tests.
    fn normal() -> ManageableArgs {
        ManageableArgs {
            alive: true,
            visible: true,
            minimized: false,
            cloaked_by_shell: false,
            higher_integrity: false,
            has_owner: false,
            style: WS_CAPTION.0,
            ex_style: 0,
            class: "Mozilla".into(),
            title: "GitHub - Firefox".into(),
            exe: "firefox.exe".into(),
            rules: Vec::new(),
        }
    }

    struct ManageableArgs {
        alive: bool,
        visible: bool,
        minimized: bool,
        cloaked_by_shell: bool,
        higher_integrity: bool,
        has_owner: bool,
        style: u32,
        ex_style: u32,
        class: String,
        title: String,
        exe: String,
        rules: Vec<Rule>,
    }

    impl ManageableArgs {
        fn run(&self) -> bool {
            is_manageable_inputs(
                self.alive,
                self.visible,
                self.minimized,
                self.cloaked_by_shell,
                self.higher_integrity,
                self.has_owner,
                self.style,
                self.ex_style,
                &self.class,
                &self.title,
                &self.exe,
                &self.rules,
            )
        }
    }

    fn rule(exe: Option<&str>, class: Option<&str>, action: RuleAction) -> Rule {
        Rule {
            exe: exe.map(str::to_string),
            class_re: class.map(|c| Regex::new(c).unwrap()),
            title_re: None,
            action,
        }
    }

    #[test]
    fn normal_app_window_is_manageable() {
        assert!(normal().run());
    }

    #[test]
    fn elevated_window_rejected() {
        // A non-elevated DWMend can't move or hide it (UIPI).
        let mut a = normal();
        a.higher_integrity = true;
        assert!(!a.run());
    }

    #[test]
    fn manage_rule_overrides_style_heuristics() {
        // e.g. a Java app whose main window is owned by a hidden app window.
        let mut a = normal();
        a.class = "SunAwtFrame".into();
        a.has_owner = true;
        a.ex_style |= WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0;
        a.style = 0;
        a.rules = vec![rule(None, Some("^SunAwtFrame$"), RuleAction::Manage)];
        assert!(a.run());
    }

    #[test]
    fn tile_rule_keeps_style_heuristics() {
        let mut a = normal();
        a.ex_style |= WS_EX_TOOLWINDOW.0;
        a.rules = vec![rule(Some("firefox.exe"), None, RuleAction::Tile)];
        assert!(!a.run());
    }

    #[test]
    fn manage_rule_cannot_override_shell_visibility_or_elevation_checks() {
        let manage_explorer = vec![rule(Some("explorer.exe"), None, RuleAction::Manage)];
        let mut taskbar = normal();
        taskbar.exe = "explorer.exe".into();
        taskbar.class = "Shell_TrayWnd".into();
        taskbar.rules = manage_explorer.clone();
        assert!(!taskbar.run());

        let mut hidden = normal();
        hidden.exe = "explorer.exe".into();
        hidden.visible = false;
        hidden.rules = manage_explorer.clone();
        assert!(!hidden.run());

        let mut elevated = normal();
        elevated.exe = "explorer.exe".into();
        elevated.higher_integrity = true;
        elevated.rules = manage_explorer;
        assert!(!elevated.run());
    }

    #[test]
    fn dead_window_rejected() {
        let mut a = normal();
        a.alive = false;
        assert!(!a.run());
    }

    #[test]
    fn invisible_window_rejected() {
        let mut a = normal();
        a.visible = false;
        assert!(!a.run());
    }

    #[test]
    fn minimized_window_rejected() {
        let mut a = normal();
        a.minimized = true;
        assert!(!a.run());
    }

    #[test]
    fn cloaked_by_shell_rejected() {
        // Virtual-desktop hidden windows must not be hijacked onto the
        // current desktop — doing so dumps every off-desktop window onto
        // workspace 1 the moment DWMend starts.
        let mut a = normal();
        a.cloaked_by_shell = true;
        assert!(!a.run());
    }

    #[test]
    fn owned_window_rejected() {
        // Owned popups (Save dialog, color picker) belong to their parent
        // app and would visually fight any tile we placed them in.
        let mut a = normal();
        a.has_owner = true;
        assert!(!a.run());
    }

    #[test]
    fn tool_window_rejected() {
        let mut a = normal();
        a.ex_style |= WS_EX_TOOLWINDOW.0;
        assert!(!a.run());
    }

    #[test]
    fn noactivate_window_rejected() {
        let mut a = normal();
        a.ex_style |= WS_EX_NOACTIVATE.0;
        assert!(!a.run());
    }

    #[test]
    fn no_caption_no_popup_rejected() {
        // Bare child-style window with no caption and no popup bit —
        // typically a borderless overlay / background sink. Shouldn't
        // be tiled.
        let mut a = normal();
        a.style = 0;
        assert!(!a.run());
    }

    #[test]
    fn popup_without_caption_is_manageable() {
        // Some games and Electron apps draw their own chrome and leave
        // WS_CAPTION off but set WS_POPUP. We intentionally accept these
        // so the user's primary launcher / app actually tiles.
        let mut a = normal();
        a.style = WS_POPUP.0;
        assert!(a.run());
    }

    #[test]
    fn shell_class_progman_rejected() {
        // The OS desktop window. Hijacking this would let the user
        // tile their wallpaper — funny once, breaks Explorer forever.
        let mut a = normal();
        a.class = "Progman".into();
        assert!(!a.run());
    }

    #[test]
    fn shell_class_match_is_case_insensitive() {
        let mut a = normal();
        a.class = "shell_traywnd".into();
        assert!(!a.run());
    }

    #[test]
    fn application_frame_host_rejected() {
        // UWP host: we manage the inner content HWND, not this frame.
        let mut a = normal();
        a.class = "ApplicationFrameHost".into();
        assert!(!a.run());
    }

    #[test]
    fn ignore_rule_vetoes_otherwise_manageable_window() {
        let rule = Rule {
            exe: Some("spotify.exe".into()),
            class_re: None,
            title_re: None,
            action: RuleAction::Ignore,
        };
        let mut a = normal();
        a.exe = "spotify.exe".into();
        a.rules = vec![rule];
        assert!(!a.run());
    }

    #[test]
    fn float_rule_keeps_window_manageable() {
        // Float means "manage but don't tile" — the WM still owns the
        // window, just lets it float in the BSP tree.
        let rule = Rule {
            exe: Some("calculator.exe".into()),
            class_re: None,
            title_re: None,
            action: RuleAction::Float,
        };
        let mut a = normal();
        a.exe = "calculator.exe".into();
        a.rules = vec![rule];
        assert!(a.run());
    }

    #[test]
    fn first_matching_rule_wins_subsequent_ignored() {
        // Tile-then-Ignore on the same exe: tile wins because it's first.
        // Documents the "first match wins" contract — if this flips, the
        // implications for user configs are large.
        let r1 = Rule {
            exe: Some("Code.exe".into()),
            class_re: None,
            title_re: None,
            action: RuleAction::Tile,
        };
        let r2 = Rule {
            exe: Some("Code.exe".into()),
            class_re: None,
            title_re: None,
            action: RuleAction::Ignore,
        };
        let mut a = normal();
        a.exe = "Code.exe".into();
        a.rules = vec![r1, r2];
        assert!(a.run());
    }

    #[test]
    fn ignore_rule_with_class_regex_filter() {
        // Only the matching class is vetoed, others stay manageable.
        let rule = Rule {
            exe: None,
            class_re: Some(Regex::new(r"^Chrome_PiP_").unwrap()),
            title_re: None,
            action: RuleAction::Ignore,
        };
        let mut a = normal();
        a.class = "Chrome_PiP_Window".into();
        a.rules = vec![rule.clone()];
        assert!(!a.run());

        let mut b = normal(); // different class
        b.rules = vec![rule];
        assert!(b.run());
    }

    #[test]
    fn an_installer_dialog_is_fixed_size() {
        // Caption, system menu and minimise box only.
        assert!(is_fixed_size(
            WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0
        ));
    }

    #[test]
    fn resizable_and_custom_chrome_windows_are_not_fixed_size() {
        assert!(!is_fixed_size(WS_OVERLAPPEDWINDOW.0));
        // Custom title bar that resizes by hit-testing.
        assert!(!is_fixed_size(WS_POPUP.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0));
        // Dropped the sizing border but can still maximise.
        assert!(!is_fixed_size(
            WS_CAPTION.0 | WS_SYSMENU.0 | WS_MAXIMIZEBOX.0
        ));
    }
}
