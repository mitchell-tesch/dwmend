//! TOML config parsing + window rule matching.
//!
//! The TOML schema is documented in `assets/config.toml`. Two pieces here:
//!
//! * `Config` — the deserialized shape of the file.
//! * `Rule` / `RuleAction` — runtime forms of `[[rules]]` entries, with
//!   compiled regex matchers.
//!
//! The keybinding section is parsed at a higher level (in `hotkey.rs`) where
//! VK / modifier names are known.

use color_eyre::Result;
use color_eyre::eyre::eyre;
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub general: General,
    /// Whether colours follow Windows' light/dark mode and accent colour.
    /// Every colour key elsewhere overrides the theme when set.
    pub theme: Theme,
    /// Status bar customisation: height, per-segment toggles, colours.
    /// All fields default to the v0.1 hard-coded values, so omitting
    /// the `[bar]` section keeps the previous look exactly.
    pub bar: Bar,
    /// Notification toast subsystem. Defaults match the built-in
    /// [`dwmend::ui::toast::ToastConfig::default`] so omitting this
    /// section keeps the previously hard-coded behaviour.
    pub notifications: Notifications,
    /// Window peek (sticky-mode picker overlay). Defaults match
    /// [`dwmend::ui::peek::PeekConfig::default`].
    pub peek: Peek,
    /// Raw "key combo string" → "action string" map, layered over the
    /// built-in defaults ([`default_keybindings`]) in `hotkey.rs`.
    pub keybindings: HashMap<String, String>,
    /// Raw rule entries — parse into `Rule` via `Self::compile_rules`.
    #[serde(rename = "rules", default)]
    pub raw_rules: Vec<RawRule>,
    /// Keys in the file that DWMend doesn't know, usually typos, described
    /// for messages. Filled in by [`Config::parse`].
    #[serde(skip)]
    pub unknown_keys: Vec<String>,
    /// Sizes outside their allowed range, which [`Config::parse`] clamped,
    /// described for messages.
    #[serde(skip)]
    pub out_of_range: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct General {
    pub gap: i32,
    pub outer_gap_top: i32,
    pub outer_gap_right: i32,
    pub outer_gap_bottom: i32,
    pub outer_gap_left: i32,
    pub workspace_count: u32,
    pub on_workspace_already_visible: AlreadyVisible,
    /// Color of the focused-window highlight overlay, as `"#RRGGBB"`.
    /// Empty follows the theme's accent.
    pub focused_border_color: String,
    /// Thickness in pixels of the focused-window highlight overlay.
    /// Set to 0 to disable the overlay entirely.
    pub border_width: i32,
    /// Inner corner radius of the focused-window highlight overlay, in
    /// pixels. Defaults to 8 — the same radius the Windows 11 DWM uses for
    /// rounded windows, so the overlay frame hugs each window's corner
    /// cleanly. Set to 0 for a sharp-cornered rectangular frame.
    pub corner_radius: i32,
    /// Show a thin status bar at the top of each monitor.
    pub bar_enabled: bool,
    /// Initial BSP layout mode applied to every workspace at startup.
    /// Runtime swaps via the `toggle_layout` action are workspace-local
    /// and survive until the next config reload, which re-applies this
    /// value to every workspace.
    pub layout: LayoutKind,
    /// What to do when an app brings forward a window that lives on a
    /// hidden workspace (e.g. clicking a link opens your browser on
    /// another workspace).
    pub on_hidden_window_activated: HiddenWindowActivation,
    /// What `$mod` stands for in `[keybindings]` combos, e.g. `"ALT"` or
    /// `"SUPER+SHIFT"`. Modifiers only.
    #[serde(rename = "mod")]
    pub modifier: String,
    /// Workspace number → name shown next to the number on the bar, e.g.
    /// `{ 1 = "web" }`.
    pub workspace_names: BTreeMap<String, String>,
}

/// TOML-facing choice for [`General::on_hidden_window_activated`].
#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HiddenWindowActivation {
    /// Bring the window's workspace to the focused monitor and focus it.
    #[default]
    Switch,
    /// Move the window onto the focused workspace.
    MoveHere,
}

impl From<HiddenWindowActivation> for crate::state::HiddenActivationBehaviour {
    fn from(v: HiddenWindowActivation) -> Self {
        match v {
            HiddenWindowActivation::Switch => Self::Switch,
            HiddenWindowActivation::MoveHere => Self::MoveHere,
        }
    }
}

/// TOML-facing layout selector. Mapped onto
/// [`dwmend_layout::bsp::LayoutMode`] in `daemon.rs` to keep the layout
/// crate's public surface free of `serde` dependencies.
#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LayoutKind {
    /// Aspect-ratio driven splits (default — i3 / Hyprland behaviour).
    #[default]
    Dwindle,
    /// Alternating axis splits (canonical BSP spiral).
    Spiral,
}

impl Default for General {
    fn default() -> Self {
        Self {
            gap: 8,
            outer_gap_top: 0,
            outer_gap_right: 0,
            outer_gap_bottom: 0,
            outer_gap_left: 0,
            workspace_count: 10,
            on_workspace_already_visible: AlreadyVisible::Swap,
            focused_border_color: String::new(),
            border_width: 3,
            corner_radius: dwmend_platform::focus_border::DEFAULT_RADIUS,
            bar_enabled: true,
            layout: LayoutKind::Dwindle,
            on_hidden_window_activated: HiddenWindowActivation::Switch,
            modifier: "ALT".to_string(),
            workspace_names: BTreeMap::new(),
        }
    }
}

/// Status bar settings: dimensions, per-segment toggles, theme colours.
///
/// Every field is hot-reloadable: `height` (and `general.bar_enabled`)
/// via `bar::set_height` / `bar::set_visible` plus a regap, colours via
/// `bar::set_colors`, segment toggles via `bar::set_segments`.
#[derive(Debug, Deserialize, Clone)]
#[serde(default)]
pub struct Bar {
    /// Bar height in pixels, 16 to 200.
    pub height: i32,
    /// Show the app icon at the very left of the bar.
    pub show_icon: bool,
    /// Show workspace pills.
    pub show_workspaces: bool,
    /// Show the focused window's title centred on the bar.
    pub show_focused_title: bool,
    /// Show the focused window's icon before its title.
    pub show_focused_icon: bool,
    /// Show the focused window's state (floating, full screen, maximised)
    /// after its title.
    pub show_window_state: bool,
    /// Show the live clock at the right edge.
    pub show_clock: bool,
    /// The clock's time: "short" or "long" (the Windows formats), or a
    /// Windows format picture such as "HH:mm:ss".
    pub time_format: String,
    /// The date before the time: "short", "long", a picture such as
    /// "ddd d MMM", or "" for none.
    pub date_format: String,
    /// Show the battery indicator (collapses on devices without one).
    pub show_battery: bool,
    /// Show the network indicator (collapses when no adapter is up).
    pub show_network: bool,
    /// Show the output volume (scroll over it to change it, click to mute).
    pub show_volume: bool,
    /// Show CPU and memory use (click for Task Manager).
    pub show_system: bool,
    /// Show the "PAUSED" right-edge indicator while DWMend is paused.
    pub show_pause_indicator: bool,
    /// Show the layout of the bar's workspace (dwindle, spiral, monocle)
    /// after the workspace pills.
    pub show_layout: bool,
    /// Theme colours.
    pub colors: BarColorsConfig,
}

impl Default for Bar {
    fn default() -> Self {
        Self {
            // Height default mirrors `ui::bar::DEFAULT_HEIGHT`. Duplicated
            // as a literal here because `dwmend-layout` (which `config.rs`
            // could otherwise pull from) doesn't know about the bar, and
            // we'd rather avoid pulling the host crate into the platform
            // dep graph just to share one i32.
            height: 28,
            show_icon: true,
            show_workspaces: true,
            show_focused_title: true,
            show_focused_icon: true,
            show_window_state: true,
            show_clock: true,
            time_format: "short".to_string(),
            date_format: "ddd d MMM".to_string(),
            show_battery: true,
            show_network: true,
            show_volume: true,
            show_system: true,
            show_pause_indicator: true,
            show_layout: false,
            colors: BarColorsConfig::default(),
        }
    }
}

/// `[bar.colors]` sub-table. Each value is an `"#RRGGBB"` string parsed
/// via [`parse_border_color`] at apply time; an empty one (the default)
/// follows the theme.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct BarColorsConfig {
    /// Bar background fill.
    pub background: String,
    /// Default text colour for inactive workspace numbers, focused title,
    /// clock / battery / network glyphs.
    pub foreground: String,
    /// Active workspace pill fill.
    pub active_bg: String,
    /// Active workspace pill text.
    pub active_fg: String,
    /// 1-px outline drawn on a pill whose workspace is visible on a
    /// *different* monitor.
    pub visible_outline: String,
    /// Dimmed text used for empty inactive workspaces.
    pub dim_fg: String,
    /// DWMend's icon at the left of the bar.
    pub icon: String,
    /// A hidden workspace's pill while one of its windows wants attention,
    /// and its text.
    pub attention: String,
    pub attention_fg: String,
}

/// Notification toast subsystem settings. Mirrors the runtime shape of
/// [`dwmend::ui::toast::ToastConfig`] in TOML so the daemon can hot-
/// reload the whole struct without restarting the listener thread.
#[derive(Debug, Deserialize, Clone)]
#[serde(default)]
pub struct Notifications {
    /// Master switch. When `false`, every `notify` call (hotkey or
    /// IPC) becomes a silent no-op and existing log lines remain the
    /// only feedback. The listener thread stays alive so flipping
    /// this back to `true` via reload re-enables toasts immediately.
    pub enabled: bool,
    /// Hold-phase duration in milliseconds. The fade-in (~150 ms) and
    /// fade-out (~200 ms) are fixed and added on top, so a `ttl_ms`
    /// of 2200 gives a total visible lifetime of ~2.55 s.
    pub ttl_ms: u32,
    /// Maximum concurrent toasts on a single monitor. Beyond this,
    /// the oldest active toast is forced into fade-out.
    pub max_concurrent: u32,
    /// Stack anchor corner. Currently only `"top_right"` is wired up;
    /// other corners may be added without breaking older configs.
    pub anchor: NotificationAnchor,
    /// Severity colour palette.
    pub colors: NotificationColors,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            enabled: true,
            ttl_ms: 2200,
            max_concurrent: 3,
            anchor: NotificationAnchor::TopRight,
            colors: NotificationColors::default(),
        }
    }
}

/// TOML-facing toast anchor selector. Mapped onto
/// [`dwmend::ui::toast::ToastAnchor`] in `daemon.rs`.
#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NotificationAnchor {
    #[default]
    TopRight,
}

/// `[notifications.colors]` sub-table. Each value is a `"#RRGGBB"`
/// string parsed at apply time; an empty one (the default) follows the
/// theme: info in the accent colour, warn amber and error red.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(default)]
pub struct NotificationColors {
    pub info_bg: String,
    pub info_fg: String,
    pub warn_bg: String,
    pub warn_fg: String,
    pub error_bg: String,
    pub error_fg: String,
}

/// Window-peek overlay settings. Mirrors the runtime
/// [`dwmend::ui::peek::PeekConfig`].
#[derive(Debug, Deserialize, Clone)]
#[serde(default)]
pub struct Peek {
    /// Master switch. False makes peek_* actions silent no-ops.
    pub enabled: bool,
    /// Overlay width as a fraction of the focused monitor's width.
    /// Clamped to 0.3..=1.0 at apply time.
    pub width_ratio: f32,
    /// Cell aspect ratio (width / height).
    pub cell_aspect: f32,
    /// Min cell width in pixels. Cells never shrink below this.
    pub cell_min_w: i32,
    /// Max cell width in pixels.
    pub cell_max_w: i32,
    /// Show window titles below each thumbnail.
    pub show_titles: bool,
    /// Background fill of the overlay (`"#RRGGBB"`). Empty follows the
    /// theme.
    pub background: String,
    /// Default text colour (titles + footer hint). Empty follows the
    /// theme.
    pub foreground: String,
    /// Highlight ring colour around the selected cell. Empty
    /// string means "use general.focused_border_color".
    pub highlight: String,
}

impl Default for Peek {
    fn default() -> Self {
        Self {
            enabled: true,
            width_ratio: 0.8,
            cell_aspect: 1.6,
            cell_min_w: 140,
            cell_max_w: 280,
            show_titles: true,
            background: String::new(),
            foreground: String::new(),
            highlight: String::new(),
        }
    }
}

/// `[theme]`: what the colours left unset elsewhere follow.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct Theme {
    pub mode: ThemeMode,
    /// `"system"` for Windows' accent colour, or `"#RRGGBB"`.
    pub accent: String,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            mode: ThemeMode::System,
            accent: "system".to_string(),
        }
    }
}

impl Theme {
    /// The accent set in the config, or `None` to follow Windows (also
    /// when the value doesn't parse, which [`Config::problems`] reports).
    pub fn accent_override(&self) -> Option<u32> {
        if self.accent.trim().eq_ignore_ascii_case("system") {
            return None;
        }
        parse_border_color(&self.accent).ok()
    }
}

/// `[theme] mode`.
#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// Follow Windows' mode (the taskbar's, under "Choose your mode").
    #[default]
    System,
    Dark,
    Light,
}

/// Parse a `"#RRGGBB"` (or `"RRGGBB"`) string into a Win32 `COLORREF`
/// (`0x00BBGGRR`).
pub fn parse_border_color(s: &str) -> color_eyre::Result<u32> {
    let hex = s.trim().strip_prefix('#').unwrap_or_else(|| s.trim());
    if hex.len() != 6 {
        return Err(eyre!("border color `{s}` must be `#RRGGBB`"));
    }
    let r = u8::from_str_radix(&hex[0..2], 16).map_err(|e| eyre!("bad R in `{s}`: {e}"))?;
    let g = u8::from_str_radix(&hex[2..4], 16).map_err(|e| eyre!("bad G in `{s}`: {e}"))?;
    let b = u8::from_str_radix(&hex[4..6], 16).map_err(|e| eyre!("bad B in `{s}`: {e}"))?;
    Ok(dwmend_platform::dwm::rgb(r, g, b))
}

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum AlreadyVisible {
    FocusOtherMonitor,
    Swap,
}

impl From<AlreadyVisible> for crate::state::AlreadyVisibleBehaviour {
    fn from(v: AlreadyVisible) -> Self {
        match v {
            AlreadyVisible::FocusOtherMonitor => Self::FocusOtherMonitor,
            AlreadyVisible::Swap => Self::Swap,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct RawRule {
    #[serde(rename = "match")]
    pub matcher: RuleMatcher,
    pub action: RawRuleAction,
    /// Required when `action = "workspace"`; ignored otherwise. Resolved
    /// into [`RuleAction::Workspace`] by [`Config::compile_rules`].
    pub workspace: Option<u32>,
}

#[derive(Debug, Deserialize, Default)]
pub struct RuleMatcher {
    /// Match against the executable's basename (case-insensitive equality).
    pub exe: Option<String>,
    /// Regex on the window class.
    pub class: Option<String>,
    /// Regex on the window title.
    pub title: Option<String>,
}

/// Wire-level action tag. Lives only as long as TOML deserialisation; the
/// host crate consumes the compiled [`RuleAction`] which folds the
/// `workspace` sibling field in for the `Workspace` variant.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RawRuleAction {
    Ignore,
    Float,
    Tile,
    /// Manage the window even if DWMend's style checks would skip it.
    Manage,
    /// Pin the window to a specific workspace at admit time. The
    /// workspace number is supplied via the rule's sibling `workspace`
    /// key — see [`RawRule`].
    Workspace,
}

/// Resolved rule action consumed by `filter.rs` / `commands.rs`.
///
/// `Workspace(N)` carries the validated workspace number so admit-time
/// dispatch never has to revisit the raw TOML representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleAction {
    Ignore,
    Float,
    /// Keep the window tiled. Windows tile by default, so this mainly stops
    /// later rules (e.g. a broader `ignore`) from matching it.
    Tile,
    /// Like `Tile`, but also manages windows DWMend normally skips: owned
    /// windows, tool windows, and windows that refuse activation.
    Manage,
    Workspace(u32),
}

/// A compiled rule — matchers as `Regex` for fast repeated evaluation.
#[derive(Debug, Clone)]
pub struct Rule {
    pub exe: Option<String>, // case-insensitive equality
    pub class_re: Option<Regex>,
    pub title_re: Option<Regex>,
    pub action: RuleAction,
}

impl Rule {
    pub fn matches(&self, exe: &str, class: &str, title: &str) -> bool {
        // At least one matcher must be present; if none, treat as never match.
        let mut any = false;
        if let Some(want) = &self.exe {
            any = true;
            if !want.eq_ignore_ascii_case(exe) {
                return false;
            }
        }
        if let Some(re) = &self.class_re {
            any = true;
            if !re.is_match(class) {
                return false;
            }
        }
        if let Some(re) = &self.title_re {
            any = true;
            if !re.is_match(title) {
                return false;
            }
        }
        any
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| eyre!("read config {}: {e}", path.display()))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        Self::parse(&text).map_err(|e| eyre!("{name} {e}"))
    }

    /// Parse config text. Errors read like `line 12, column 3: duplicate
    /// key` so they fit in a log line or toast. Unknown keys don't fail the
    /// parse; they're listed in [`Config::unknown_keys`].
    pub fn parse(text: &str) -> std::result::Result<Self, String> {
        let describe = |e: toml::de::Error| describe_toml_error(text, &e);
        let de = toml::Deserializer::parse(text).map_err(describe)?;
        let mut unknown = Vec::new();
        let mut cfg: Self =
            serde_ignored::deserialize(de, |path| unknown.push(describe_unknown_key(&path)))
                .map_err(describe)?;
        cfg.unknown_keys = unknown;
        // A bad `mod` would break every `$mod` binding at once, so it
        // rejects the whole config instead of being skipped like one bad
        // binding.
        crate::hotkey::parse_modifiers(&cfg.general.modifier)
            .map_err(|e| format!("[general] mod: {e}"))?;
        cfg.clamp_sizes();
        cfg.forget_v02_default_colors();
        Ok(cfg)
    }

    /// Up to v0.2 DWMend wrote its whole default config on first run,
    /// colours included, so every existing config pins the old palette. A
    /// colour still at its old default is taken as unset, so it follows the
    /// theme like a new config's.
    fn forget_v02_default_colors(&mut self) {
        let bar = &mut self.bar.colors;
        let toast = &mut self.notifications.colors;
        let peek = &mut self.peek;
        let old_defaults: [(&mut String, &str); 15] = [
            (&mut self.general.focused_border_color, "#4FC3F7"),
            (&mut bar.background, "#1E1E2E"),
            (&mut bar.foreground, "#C0C0C0"),
            (&mut bar.active_bg, "#4FC3F7"),
            (&mut bar.active_fg, "#101018"),
            (&mut bar.visible_outline, "#808080"),
            (&mut bar.dim_fg, "#606060"),
            (&mut toast.info_bg, "#4FC3F7"),
            (&mut toast.info_fg, "#101018"),
            (&mut toast.warn_bg, "#F9A825"),
            (&mut toast.warn_fg, "#101018"),
            (&mut toast.error_bg, "#E53935"),
            (&mut toast.error_fg, "#FFFFFF"),
            (&mut peek.background, "#1E1E2E"),
            (&mut peek.foreground, "#C0C0C0"),
        ];
        for (value, old) in old_defaults {
            if parse_border_color(value).ok() == parse_border_color(old).ok() {
                value.clear();
            }
        }
    }

    /// Pull every size into a range DWMend can lay out, so a typo such as
    /// `gap = 80000` can't overflow the layout maths or hang peek, and list
    /// each one changed in [`Config::out_of_range`].
    fn clamp_sizes(&mut self) {
        let found = &mut self.out_of_range;
        let g = &mut self.general;
        clamp_setting(found, "general.gap", &mut g.gap, 0, 200);
        clamp_setting(
            found,
            "general.outer_gap_top",
            &mut g.outer_gap_top,
            -200,
            500,
        );
        clamp_setting(
            found,
            "general.outer_gap_right",
            &mut g.outer_gap_right,
            -200,
            500,
        );
        clamp_setting(
            found,
            "general.outer_gap_bottom",
            &mut g.outer_gap_bottom,
            -200,
            500,
        );
        clamp_setting(
            found,
            "general.outer_gap_left",
            &mut g.outer_gap_left,
            -200,
            500,
        );
        clamp_setting(
            found,
            "general.workspace_count",
            &mut g.workspace_count,
            1,
            50,
        );
        clamp_setting(found, "general.border_width", &mut g.border_width, 0, 50);
        clamp_setting(found, "general.corner_radius", &mut g.corner_radius, 0, 100);
        clamp_setting(found, "bar.height", &mut self.bar.height, 16, 200);
        let p = &mut self.peek;
        let defaults = Peek::default();
        finite_setting(
            found,
            "peek.width_ratio",
            &mut p.width_ratio,
            defaults.width_ratio,
        );
        finite_setting(
            found,
            "peek.cell_aspect",
            &mut p.cell_aspect,
            defaults.cell_aspect,
        );
        clamp_setting(found, "peek.cell_min_w", &mut p.cell_min_w, 0, 4000);
        clamp_setting(found, "peek.cell_max_w", &mut p.cell_max_w, 0, 4000);
    }

    /// Everything wrong with the config that DWMend works around rather
    /// than rejecting: unknown keys, rules that don't compile or can never
    /// match, keybindings that don't parse, and colours that aren't
    /// `#RRGGBB` (the daemon falls back to the default colour). Reported by
    /// `dwmend config check`, and in the log and a toast when the config
    /// loads.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = self.unknown_keys.clone();
        problems.extend(self.out_of_range.iter().cloned());
        if let Err(e) = self.compile_rules() {
            problems.push(format!("rules: {e}"));
        }
        for (i, raw) in self.raw_rules.iter().enumerate() {
            let m = &raw.matcher;
            if m.exe.is_none() && m.class.is_none() && m.title.is_none() {
                problems.push(format!(
                    "rule {} has no match.exe, match.class or match.title, so it never matches",
                    i + 1
                ));
            }
        }
        let (_, mut binding_errors) = crate::hotkey::HotkeyRouter::for_config(self);
        binding_errors.sort();
        problems.extend(
            binding_errors
                .into_iter()
                .map(|e| format!("keybindings: {e}")),
        );
        let count = self.general.workspace_count;
        for key in self.general.workspace_names.keys() {
            if !key
                .trim()
                .parse::<u32>()
                .is_ok_and(|n| (1..=count).contains(&n))
            {
                problems.push(format!(
                    "general.workspace_names: `{key}` isn't a workspace number (1 to {count})"
                ));
            }
        }

        let bar = &self.bar.colors;
        let toast = &self.notifications.colors;
        let peek = &self.peek;
        let colors = [
            (
                "general.focused_border_color",
                &self.general.focused_border_color,
            ),
            ("bar.colors.background", &bar.background),
            ("bar.colors.foreground", &bar.foreground),
            ("bar.colors.active_bg", &bar.active_bg),
            ("bar.colors.active_fg", &bar.active_fg),
            ("bar.colors.visible_outline", &bar.visible_outline),
            ("bar.colors.dim_fg", &bar.dim_fg),
            ("bar.colors.icon", &bar.icon),
            ("bar.colors.attention", &bar.attention),
            ("bar.colors.attention_fg", &bar.attention_fg),
            ("notifications.colors.info_bg", &toast.info_bg),
            ("notifications.colors.info_fg", &toast.info_fg),
            ("notifications.colors.warn_bg", &toast.warn_bg),
            ("notifications.colors.warn_fg", &toast.warn_fg),
            ("notifications.colors.error_bg", &toast.error_bg),
            ("notifications.colors.error_fg", &toast.error_fg),
            ("peek.background", &peek.background),
            ("peek.foreground", &peek.foreground),
            ("peek.highlight", &peek.highlight),
        ];
        for (name, value) in colors {
            // Empty follows the theme.
            if value.trim().is_empty() {
                continue;
            }
            if let Err(e) = parse_border_color(value) {
                problems.push(format!("{name} = \"{value}\": {e}"));
            }
        }
        let accent = &self.theme.accent;
        if !accent.trim().eq_ignore_ascii_case("system")
            && let Err(e) = parse_border_color(accent)
        {
            problems.push(format!(
                "theme.accent = \"{accent}\" isn't \"system\" or a colour: {e}"
            ));
        }
        problems
    }

    /// The default config shipped with DWMend. Used when the user's config
    /// can't be loaded at startup, so DWMend still starts with working
    /// keybindings instead of exiting.
    pub fn builtin_default() -> Self {
        Self::parse(DEFAULT_CONFIG_TOML).expect("the embedded default config is valid")
    }

    pub fn compile_rules(&self) -> Result<Vec<Rule>> {
        let mut out = Vec::with_capacity(self.raw_rules.len());
        for raw in &self.raw_rules {
            let class_re = raw
                .matcher
                .class
                .as_deref()
                .map(|s| Regex::new(s).map_err(|e| eyre!("bad class regex `{s}`: {e}")))
                .transpose()?;
            let title_re = raw
                .matcher
                .title
                .as_deref()
                .map(|s| Regex::new(s).map_err(|e| eyre!("bad title regex `{s}`: {e}")))
                .transpose()?;
            // Resolve the wire-level action tag into the runtime variant.
            // The `Workspace` tag REQUIRES the sibling `workspace` field;
            // a missing or zero value is a hard error so a config typo
            // doesn't silently fall back to "no rule".
            let action = match raw.action {
                RawRuleAction::Ignore => RuleAction::Ignore,
                RawRuleAction::Float => RuleAction::Float,
                RawRuleAction::Tile => RuleAction::Tile,
                RawRuleAction::Manage => RuleAction::Manage,
                RawRuleAction::Workspace => {
                    let n = raw.workspace.ok_or_else(|| {
                        eyre!(
                            "rule with action = \"workspace\" must set `workspace = N` \
                             (matcher: exe={:?} class={:?} title={:?})",
                            raw.matcher.exe,
                            raw.matcher.class,
                            raw.matcher.title
                        )
                    })?;
                    if n == 0 {
                        return Err(eyre!(
                            "rule workspace must be >= 1 (matcher: exe={:?} class={:?} title={:?})",
                            raw.matcher.exe,
                            raw.matcher.class,
                            raw.matcher.title
                        ));
                    }
                    RuleAction::Workspace(n)
                }
            };
            out.push(Rule {
                exe: raw.matcher.exe.clone(),
                class_re,
                title_re,
                action,
            });
        }
        Ok(out)
    }
}

/// Clamp `value` into `min..=max`, describing the change in `found`.
fn clamp_setting<T: PartialOrd + Copy + std::fmt::Display>(
    found: &mut Vec<String>,
    name: &str,
    value: &mut T,
    min: T,
    max: T,
) {
    let clamped = if *value < min {
        min
    } else if *value > max {
        max
    } else {
        return;
    };
    found.push(format!(
        "{name} = {value} is out of range ({min} to {max}); using {clamped}"
    ));
    *value = clamped;
}

/// Replace a NaN or infinite `value` with `default`, describing the change
/// in `found`.
fn finite_setting(found: &mut Vec<String>, name: &str, value: &mut f32, default: f32) {
    if !value.is_finite() {
        found.push(format!("{name} = {value} isn't a number; using {default}"));
        *value = default;
    }
}

/// The environment variable that moves DWMend's files into one folder, for
/// test runs and portable setups: the config is `<DWMEND_HOME>\config.toml`
/// and the logs and crash snapshot go in `<DWMEND_HOME>\logs`.
pub const HOME_ENV: &str = "DWMEND_HOME";

fn home_override() -> Option<std::path::PathBuf> {
    let home = std::env::var_os(HOME_ENV).filter(|v| !v.is_empty())?;
    std::path::absolute(home).ok()
}

/// Resolve the canonical config path: `%APPDATA%\dwmend\config.toml`, or
/// `<DWMEND_HOME>\config.toml`.
pub fn default_path() -> Result<std::path::PathBuf> {
    if let Some(home) = home_override() {
        return Ok(home.join("config.toml"));
    }
    let appdata =
        dirs::config_dir().ok_or_else(|| eyre!("could not resolve %APPDATA% (config_dir)"))?;
    Ok(appdata.join("dwmend").join("config.toml"))
}

/// Resolve the data dir for logs / hwnd snapshots: `%LOCALAPPDATA%\dwmend`,
/// or `<DWMEND_HOME>\logs`.
pub fn data_dir() -> Result<std::path::PathBuf> {
    if let Some(home) = home_override() {
        return Ok(home.join("logs"));
    }
    let local = dirs::data_local_dir()
        .ok_or_else(|| eyre!("could not resolve %LOCALAPPDATA% (data_local_dir)"))?;
    Ok(local.join("dwmend"))
}

/// The default config, as shipped in `assets/config.toml`. Written to the
/// user's config path on first run and used as a fallback when their config
/// can't be loaded.
pub const DEFAULT_CONFIG_TOML: &str = include_str!("../../../assets/config.toml");

/// The built-in keybindings (the shipped config's `[keybindings]`), which
/// every config's own table is layered over.
pub fn default_keybindings() -> &'static HashMap<String, String> {
    static DEFAULTS: std::sync::LazyLock<HashMap<String, String>> =
        std::sync::LazyLock::new(|| Config::builtin_default().keybindings);
    &DEFAULTS
}

/// Write the embedded default config to `path` if it doesn't already exist.
/// Returns true if a file was placed at `path` by this call.
pub fn ensure_default(path: &Path) -> Result<bool> {
    if path.exists() {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    std::fs::write(path, DEFAULT_CONFIG_TOML)?;
    Ok(true)
}

/// Describe a key the config doesn't know, e.g. `unknown key general.gapp`
/// or `unknown key match.exee in rule 2`.
fn describe_unknown_key(path: &serde_ignored::Path) -> String {
    enum Part {
        Key(String),
        Index(usize),
    }
    fn collect(path: &serde_ignored::Path, out: &mut Vec<Part>) {
        use serde_ignored::Path;
        match path {
            Path::Root => {}
            Path::Seq { parent, index } => {
                collect(parent, out);
                out.push(Part::Index(*index));
            }
            Path::Map { parent, key } => {
                collect(parent, out);
                out.push(Part::Key(key.clone()));
            }
            Path::Some { parent }
            | Path::NewtypeStruct { parent }
            | Path::NewtypeVariant { parent } => collect(parent, out),
        }
    }
    fn join(parts: &[Part]) -> String {
        let mut s = String::new();
        for part in parts {
            match part {
                Part::Key(k) => {
                    if !s.is_empty() {
                        s.push('.');
                    }
                    s.push_str(k);
                }
                Part::Index(i) => s.push_str(&format!("[{i}]")),
            }
        }
        s
    }

    let mut parts = Vec::new();
    collect(path, &mut parts);
    match parts.as_slice() {
        [Part::Key(rules), Part::Index(i), rest @ ..] if rules == "rules" && !rest.is_empty() => {
            format!("unknown key {} in rule {}", join(rest), i + 1)
        }
        _ => format!("unknown key {}", join(&parts)),
    }
}

/// One-line description of a TOML error: `line L, column C: message`.
fn describe_toml_error(text: &str, e: &toml::de::Error) -> String {
    let message = e.message().trim();
    let Some(span) = e.span() else {
        return message.to_string();
    };
    let before = text.get(..span.start).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    format!("line {line}, column {column}: {message}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_border_color_with_hash() {
        // #4FC3F7 (sky blue): R=0x4F G=0xC3 B=0xF7
        // COLORREF layout is 0x00BBGGRR.
        assert_eq!(parse_border_color("#4FC3F7").unwrap(), 0x00F7C34F);
    }

    #[test]
    fn parse_border_color_without_hash() {
        assert_eq!(parse_border_color("4FC3F7").unwrap(), 0x00F7C34F);
    }

    #[test]
    fn parse_border_color_pure_components() {
        assert_eq!(parse_border_color("#FF0000").unwrap(), 0x000000FF); // pure red
        assert_eq!(parse_border_color("#00FF00").unwrap(), 0x0000FF00); // pure green
        assert_eq!(parse_border_color("#0000FF").unwrap(), 0x00FF0000); // pure blue
        assert_eq!(parse_border_color("#000000").unwrap(), 0);
        assert_eq!(parse_border_color("#FFFFFF").unwrap(), 0x00FFFFFF);
    }

    #[test]
    fn parse_border_color_trims_whitespace() {
        assert_eq!(parse_border_color("  #4FC3F7  ").unwrap(), 0x00F7C34F);
    }

    #[test]
    fn parse_border_color_rejects_short_hex() {
        assert!(parse_border_color("#FFF").is_err());
        assert!(parse_border_color("").is_err());
    }

    #[test]
    fn parse_border_color_rejects_long_hex() {
        assert!(parse_border_color("#FFFFFFFF").is_err());
    }

    #[test]
    fn parse_border_color_rejects_non_hex() {
        assert!(parse_border_color("#GGGGGG").is_err());
        assert!(parse_border_color("#12345Z").is_err());
    }

    // ---- Rule::matches ---------------------------------------------------
    //
    // Rule matching is the heart of the user `[[rules]]` block. The audit
    // flagged `filter::is_manageable` as the most-dangerous-untested-path
    // — the rule layer is the lever that path uses to admit or veto
    // windows, so the contract here directly drives what gets tiled.

    fn rule(
        exe: Option<&str>,
        class: Option<&str>,
        title: Option<&str>,
        action: RuleAction,
    ) -> Rule {
        Rule {
            exe: exe.map(str::to_string),
            class_re: class.map(|s| Regex::new(s).expect("class regex")),
            title_re: title.map(|s| Regex::new(s).expect("title regex")),
            action,
        }
    }

    #[test]
    fn rule_with_no_matchers_never_matches() {
        // Defensive: a `[[rules]]` block with no exe/class/title selectors
        // is almost certainly a config typo. We treat it as "match nothing"
        // so it can't accidentally Ignore every window in the system.
        let r = rule(None, None, None, RuleAction::Ignore);
        assert!(!r.matches("anything.exe", "AnyClass", "Any Title"));
    }

    #[test]
    fn rule_exe_match_is_case_insensitive() {
        let r = rule(Some("Spotify.exe"), None, None, RuleAction::Ignore);
        assert!(r.matches("spotify.exe", "Whatever", ""));
        assert!(r.matches("SPOTIFY.EXE", "Whatever", ""));
        assert!(!r.matches("firefox.exe", "Whatever", ""));
    }

    #[test]
    fn rule_class_regex_anchors_explicitly() {
        // We do not auto-anchor; an unanchored pattern matches anywhere.
        // Documents the contract so users authoring rules know whether
        // `^Foo` or `Foo` is needed.
        let anchored = rule(None, Some("^Chrome_"), None, RuleAction::Ignore);
        assert!(anchored.matches("", "Chrome_PiP", ""));
        assert!(!anchored.matches("", "OtherChrome_", ""));

        let unanchored = rule(None, Some("Chrome"), None, RuleAction::Ignore);
        assert!(unanchored.matches("", "OtherChromeWindow", ""));
    }

    #[test]
    fn rule_title_regex_match() {
        let r = rule(None, None, Some(r"^Picture in Picture"), RuleAction::Float);
        assert!(r.matches("", "Chrome_WidgetWin_1", "Picture in Picture"));
        assert!(!r.matches("", "Chrome_WidgetWin_1", "GitHub - Chrome"));
    }

    #[test]
    fn rule_with_multiple_matchers_requires_all_to_pass() {
        // Both exe AND title must match. A window with the right exe but
        // wrong title is NOT covered — keeps `[[rules]]` precise rather
        // than firing on every window from the same app.
        let r = rule(
            Some("chrome.exe"),
            None,
            Some(r"^Picture in Picture"),
            RuleAction::Float,
        );
        assert!(r.matches("chrome.exe", "Chrome_WidgetWin_1", "Picture in Picture"));
        assert!(!r.matches("chrome.exe", "Chrome_WidgetWin_1", "GitHub - Chrome"));
        assert!(!r.matches("firefox.exe", "Chrome_WidgetWin_1", "Picture in Picture"));
    }

    #[test]
    fn rule_action_value_is_preserved() {
        // A trivial round-trip; guards against accidental "always Ignore"
        // refactors of `RuleAction` propagation through the matcher.
        let r = rule(Some("a.exe"), None, None, RuleAction::Workspace(7));
        assert!(matches!(r.action, RuleAction::Workspace(7)));
    }

    #[test]
    fn builtin_default_config_is_valid() {
        // Startup falls back to this config when the user's is broken, so it
        // must always parse and its rules must compile.
        let cfg = Config::builtin_default();
        assert!(cfg.compile_rules().is_ok());
        assert!(!cfg.keybindings.is_empty());
    }

    #[test]
    fn omitted_settings_match_the_shipped_config() {
        // A config that leaves out keys must behave like the shipped one,
        // which the README documents.
        let omitted = Config::parse("").unwrap();
        let shipped = Config::builtin_default();
        assert_eq!(
            format!("{:?}", omitted.general),
            format!("{:?}", shipped.general)
        );
        assert_eq!(format!("{:?}", omitted.bar), format!("{:?}", shipped.bar));
        assert_eq!(
            format!("{:?}", omitted.notifications),
            format!("{:?}", shipped.notifications)
        );
        assert_eq!(format!("{:?}", omitted.peek), format!("{:?}", shipped.peek));
        assert_eq!(omitted.theme, shipped.theme);
    }

    #[test]
    fn the_shipped_config_has_no_problems() {
        assert_eq!(Config::builtin_default().problems(), Vec::<String>::new());
    }

    #[test]
    fn the_shipped_colour_examples_take_effect_when_uncommented() {
        let example = Regex::new(r##"(?m)^# (\w+\s*=\s*"#[0-9A-Fa-f]{6}")"##).unwrap();
        let text = example.replace_all(DEFAULT_CONFIG_TOML, "$1");
        let cfg = Config::parse(&text).unwrap();
        assert_eq!(cfg.problems(), Vec::<String>::new());
        let (bar, toast, peek) = (&cfg.bar.colors, &cfg.notifications.colors, &cfg.peek);
        for value in [
            &cfg.general.focused_border_color,
            &bar.background,
            &bar.foreground,
            &bar.active_bg,
            &bar.active_fg,
            &bar.visible_outline,
            &bar.dim_fg,
            &bar.icon,
            &bar.attention,
            &bar.attention_fg,
            &toast.info_bg,
            &toast.info_fg,
            &toast.warn_bg,
            &toast.warn_fg,
            &toast.error_bg,
            &toast.error_fg,
            &peek.background,
            &peek.foreground,
            &peek.highlight,
        ] {
            assert!(!value.is_empty(), "an example was cleared or missing");
        }
    }

    #[test]
    fn workspace_names_must_name_a_workspace() {
        let cfg = Config::parse(
            r#"
            [general]
            workspace_count = 4
            workspace_names = { 1 = "web", 4 = "chat", 5 = "five", web = "x" }
            "#,
        )
        .unwrap();
        assert_eq!(
            cfg.problems(),
            [
                "general.workspace_names: `5` isn't a workspace number (1 to 4)",
                "general.workspace_names: `web` isn't a workspace number (1 to 4)",
            ]
        );
    }

    #[test]
    fn bad_rules_bindings_and_colors_are_all_reported() {
        let cfg = Config::parse(
            r##"
            [general]
            focused_border_color = "#12345"
            [peek]
            highlight = ""
            [keybindings]
            "ALT+H" = "focus left"
            "ALT+J" = "fly away"
            [[rules]]
            match.class = "("
            action = "ignore"
            "##,
        )
        .unwrap();
        let problems = cfg.problems();
        assert_eq!(problems.len(), 3, "{problems:#?}");
        assert!(
            problems[0].starts_with("rules: bad class regex"),
            "{}",
            problems[0]
        );
        assert!(
            problems[1].starts_with("keybindings: ALT+J = fly away"),
            "{}",
            problems[1]
        );
        assert!(
            problems[2].starts_with("general.focused_border_color"),
            "{}",
            problems[2]
        );
    }

    #[test]
    fn out_of_range_sizes_are_clamped_and_reported() {
        let cfg = Config::parse(
            r#"
            [general]
            gap = 80000
            outer_gap_left = -8
            workspace_count = 0
            [bar]
            height = 5
            [peek]
            width_ratio = nan
            cell_max_w = 2147483647
            "#,
        )
        .unwrap();
        assert_eq!(cfg.general.gap, 200);
        assert_eq!(cfg.general.outer_gap_left, -8);
        assert_eq!(cfg.general.workspace_count, 1);
        assert_eq!(cfg.bar.height, 16);
        assert_eq!(cfg.peek.width_ratio, Peek::default().width_ratio);
        assert_eq!(cfg.peek.cell_max_w, 4000);
        assert_eq!(
            cfg.problems(),
            [
                "general.gap = 80000 is out of range (0 to 200); using 200",
                "general.workspace_count = 0 is out of range (1 to 50); using 1",
                "bar.height = 5 is out of range (16 to 200); using 16",
                "peek.width_ratio = NaN isn't a number; using 0.8",
                "peek.cell_max_w = 2147483647 is out of range (0 to 4000); using 4000",
            ]
        );
    }

    #[test]
    fn unknown_keys_are_reported_without_rejecting_the_config() {
        let cfg = Config::parse(
            r##"
            gap = 4
            [general]
            gapp = 4
            border_width = 5
            [genral]
            gap = 4
            [bar.colours]
            background = "#000000"
            [[rules]]
            match.exe = "a.exe"
            action = "float"
            [[rules]]
            match.exee = "b.exe"
            action = "ignore"
            "##,
        )
        .unwrap();
        assert_eq!(cfg.general.border_width, 5);
        assert_eq!(
            cfg.problems(),
            [
                "unknown key bar.colours",
                "unknown key gap",
                "unknown key general.gapp",
                "unknown key genral",
                "unknown key match.exee in rule 2",
                "rule 2 has no match.exe, match.class or match.title, so it never matches",
            ]
        );
    }

    #[test]
    fn a_bad_mod_rejects_the_config() {
        assert!(Config::parse("[general]\nmod = \"SUPER+SHIFT\"\n").is_ok());
        let err = Config::parse("[general]\nmod = \"ALT+H\"\n").unwrap_err();
        assert!(err.starts_with("[general] mod:"), "{err}");
        assert!(Config::parse("[general]\nmod = \"\"\n").is_err());
    }

    #[test]
    fn parse_errors_report_line_and_column() {
        let text = "[keybindings]\n\"ALT+H\" = \"focus left\"\n\"ALT+H\" = \"focus right\"\n";
        let err = Config::parse(text).unwrap_err();
        assert!(err.starts_with("line 3, column 1:"), "{err}");
        assert!(err.contains("duplicate key"), "{err}");
    }
}
