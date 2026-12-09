//! The colours of the bar, focus border, toasts, peek and DWMend's icon on
//! the bar and in the tray: derived from the Windows theme (see
//! [`dwmend_platform::theme`]) and `[theme]`, with any colour set in the
//! config winning.

use crate::config::{Config, ThemeMode, parse_border_color};
use crate::ui::bar::BarColors;
use crate::ui::toast::ToastColors;
use dwmend_platform::dwm::rgb;
use dwmend_platform::theme::{AccentPalette, SystemTheme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub border: u32,
    pub bar: BarColors,
    pub toast: ToastColors,
    pub peek_background: u32,
    pub peek_foreground: u32,
    pub peek_highlight: u32,
    /// The tray icon's colour.
    pub tray_icon: u32,
}

const BLACK: u32 = rgb(0, 0, 0);
const WHITE: u32 = rgb(0xFF, 0xFF, 0xFF);
const WARN_BG: u32 = rgb(0xF9, 0xA8, 0x25);
const WARN_FG: u32 = rgb(0x10, 0x10, 0x18);
const ERROR_BG: u32 = rgb(0xE5, 0x39, 0x35);
const ERROR_FG: u32 = WHITE;
/// A workspace whose window flashed, like a flashing taskbar button.
const ATTENTION: u32 = rgb(0xF7, 0x63, 0x0C);

/// The theme's colours before the config's own.
struct Base {
    /// The bar, like the taskbar.
    surface: u32,
    /// Peek, like a Windows 11 flyout.
    flyout: u32,
    text: u32,
    dim_text: u32,
    /// The border, peek's highlight and the outline of a workspace shown
    /// on another monitor.
    accent: u32,
    /// The focused workspace's pill and info toasts.
    fill: u32,
    /// Toasts in high contrast, which has no severity colours.
    high_contrast: Option<(u32, u32)>,
    /// Text on `fill` in high contrast.
    fill_text: Option<u32>,
    /// The tray icon: the accent in the shade for the taskbar it sits on,
    /// which follows Windows' mode even when `[theme] mode` doesn't.
    tray_icon: u32,
}

impl Base {
    fn new(cfg: &Config, system: &SystemTheme) -> Self {
        if let Some(hc) = system.high_contrast {
            return Self {
                surface: hc.window,
                flyout: hc.window,
                text: hc.window_text,
                dim_text: hc.gray_text,
                accent: hc.highlight,
                fill: hc.highlight,
                high_contrast: Some((hc.window, hc.window_text)),
                fill_text: Some(hc.highlight_text),
                tray_icon: hc.highlight,
            };
        }
        let light = match cfg.theme.mode {
            ThemeMode::System => system.light,
            ThemeMode::Dark => false,
            ThemeMode::Light => true,
        };
        let palette = cfg
            .theme
            .accent_override()
            .map(AccentPalette::uniform)
            .unwrap_or(system.accent);
        // Windows draws accents in a light shade on dark surfaces, and a
        // dark one on light surfaces.
        let accent = if light { palette.dark1 } else { palette.light2 };
        // Windows only offers an accent-coloured taskbar in dark mode.
        let accent_taskbar = system.accent_on_taskbar && !system.light && !light;
        Self {
            surface: match (light, accent_taskbar) {
                (true, _) => rgb(0xF3, 0xF3, 0xF3),
                // The taskbar's own shade, even when the config sets a
                // different accent for DWMend.
                (false, true) => system.accent.dark2,
                (false, false) => rgb(0x1C, 0x1C, 0x1C),
            },
            flyout: if light {
                rgb(0xF9, 0xF9, 0xF9)
            } else {
                rgb(0x2C, 0x2C, 0x2C)
            },
            text: if light { rgb(0x1A, 0x1A, 0x1A) } else { WHITE },
            dim_text: rgb(0x8A, 0x8A, 0x8A),
            accent,
            fill: accent,
            high_contrast: None,
            fill_text: None,
            tray_icon: if system.light {
                palette.dark1
            } else {
                palette.light2
            },
        }
    }

    /// Text that reads on `bg`.
    fn text_on(&self, bg: u32) -> u32 {
        match self.fill_text {
            Some(text) if bg == self.fill => text,
            _ => readable_on(bg),
        }
    }
}

/// Black or white, whichever reads better on `bg`.
fn readable_on(bg: u32) -> u32 {
    let (r, g, b) = (bg & 0xFF, (bg >> 8) & 0xFF, (bg >> 16) & 0xFF);
    // Perceived brightness (ITU-R BT.601), 0..=255000.
    if r * 299 + g * 587 + b * 114 > 150_000 {
        BLACK
    } else {
        WHITE
    }
}

/// A colour set in the config; `None` when it's empty (follow the theme) or
/// doesn't parse (reported by `Config::problems`).
fn set(value: &str) -> Option<u32> {
    if value.trim().is_empty() {
        return None;
    }
    parse_border_color(value).ok()
}

pub fn resolve(cfg: &Config, system: &SystemTheme) -> Palette {
    let base = Base::new(cfg, system);
    let bar = &cfg.bar.colors;
    let toast = &cfg.notifications.colors;
    let peek = &cfg.peek;

    let border = set(&cfg.general.focused_border_color).unwrap_or(base.accent);
    let active_bg = set(&bar.active_bg).unwrap_or(base.fill);
    let attention = set(&bar.attention).unwrap_or(match base.high_contrast {
        // Inverted, so it stands apart from the active (highlight) pill.
        Some((_, text)) => text,
        None => ATTENTION,
    });
    let attention_fg = set(&bar.attention_fg).unwrap_or(match base.high_contrast {
        Some((window, text)) if attention == text => window,
        _ => readable_on(attention),
    });
    let info_bg = set(&toast.info_bg).unwrap_or(match base.high_contrast {
        Some((bg, _)) => bg,
        None => base.fill,
    });
    let (warn_bg, warn_fg, error_bg, error_fg) = match base.high_contrast {
        Some((bg, fg)) => (bg, fg, bg, fg),
        None => (WARN_BG, WARN_FG, ERROR_BG, ERROR_FG),
    };
    let info_fg = match base.high_contrast {
        Some((bg, fg)) if info_bg == bg => fg,
        _ => base.text_on(info_bg),
    };

    Palette {
        border,
        bar: BarColors {
            background: set(&bar.background).unwrap_or(base.surface),
            foreground: set(&bar.foreground).unwrap_or(base.text),
            active_bg,
            active_fg: set(&bar.active_fg).unwrap_or_else(|| base.text_on(active_bg)),
            visible_outline: set(&bar.visible_outline).unwrap_or(base.accent),
            dim_fg: set(&bar.dim_fg).unwrap_or(base.dim_text),
            icon: set(&bar.icon).unwrap_or(base.accent),
            attention,
            attention_fg,
        },
        toast: ToastColors {
            info_bg,
            info_fg: set(&toast.info_fg).unwrap_or(info_fg),
            warn_bg: set(&toast.warn_bg).unwrap_or(warn_bg),
            warn_fg: set(&toast.warn_fg).unwrap_or(warn_fg),
            error_bg: set(&toast.error_bg).unwrap_or(error_bg),
            error_fg: set(&toast.error_fg).unwrap_or(error_fg),
        },
        peek_background: set(&peek.background).unwrap_or(base.flyout),
        peek_foreground: set(&peek.foreground).unwrap_or(base.text),
        // An unset highlight follows the border, set or not.
        peek_highlight: set(&peek.highlight).unwrap_or(border),
        tray_icon: base.tray_icon,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dwmend_platform::theme::HighContrastColors;

    const GOLD: AccentPalette = AccentPalette {
        light3: rgb(0xFD, 0xF5, 0x66),
        light2: rgb(0xFC, 0xEA, 0x27),
        light1: rgb(0xB1, 0x9B, 0x03),
        base: rgb(0x88, 0x74, 0x02),
        dark1: rgb(0x72, 0x5A, 0x02),
        dark2: rgb(0x56, 0x3A, 0x01),
        dark3: rgb(0x35, 0x15, 0x00),
    };

    fn system(light: bool) -> SystemTheme {
        SystemTheme {
            light,
            accent_on_taskbar: false,
            accent: GOLD,
            high_contrast: None,
        }
    }

    fn cfg(text: &str) -> Config {
        Config::parse(text).unwrap()
    }

    #[test]
    fn dark_mode_uses_the_light_accent_shade_on_the_taskbar_tone() {
        let p = resolve(&cfg(""), &system(false));
        assert_eq!(p.bar.background, rgb(0x1C, 0x1C, 0x1C));
        assert_eq!(p.bar.foreground, WHITE);
        assert_eq!(p.border, GOLD.light2);
        assert_eq!(p.bar.active_bg, GOLD.light2);
        assert_eq!(p.bar.active_fg, BLACK, "bright gold needs dark text");
        assert_eq!(p.peek_highlight, GOLD.light2);
        assert_eq!(p.toast.info_bg, GOLD.light2);
        assert_eq!(p.toast.error_bg, ERROR_BG);
        assert_eq!((p.bar.attention, p.bar.attention_fg), (ATTENTION, WHITE));
    }

    #[test]
    fn light_mode_uses_the_dark_accent_shade() {
        let p = resolve(&cfg(""), &system(true));
        assert_eq!(p.bar.background, rgb(0xF3, 0xF3, 0xF3));
        assert_eq!(p.bar.foreground, rgb(0x1A, 0x1A, 0x1A));
        assert_eq!(p.border, GOLD.dark1);
        assert_eq!(p.bar.active_fg, WHITE);
        assert_eq!(p.peek_background, rgb(0xF9, 0xF9, 0xF9));
    }

    #[test]
    fn the_config_can_force_a_mode_and_an_accent() {
        let c = cfg("[theme]\nmode = \"light\"\naccent = \"#0000FF\"\n");
        let p = resolve(&c, &system(false));
        assert_eq!(p.bar.background, rgb(0xF3, 0xF3, 0xF3));
        assert_eq!(p.border, rgb(0, 0, 0xFF));
        assert_eq!(p.bar.active_fg, WHITE);
    }

    #[test]
    fn an_accent_coloured_taskbar_colours_the_bar_in_dark_mode_only() {
        let mut sys = system(false);
        sys.accent_on_taskbar = true;
        assert_eq!(resolve(&cfg(""), &sys).bar.background, GOLD.dark2);
        let forced_light = cfg("[theme]\nmode = \"light\"\n");
        assert_eq!(
            resolve(&forced_light, &sys).bar.background,
            rgb(0xF3, 0xF3, 0xF3)
        );
        // A configured accent doesn't recolour the taskbar, so the bar
        // keeps the taskbar's shade and the pill stays distinct from it.
        let blue = resolve(&cfg("[theme]\naccent = \"#0000FF\"\n"), &sys);
        assert_eq!(blue.bar.background, GOLD.dark2);
        assert_eq!(blue.bar.active_bg, rgb(0, 0, 0xFF));
    }

    #[test]
    fn the_icons_follow_the_accent_and_the_tray_follows_the_taskbars_mode() {
        let p = resolve(&cfg(""), &system(false));
        assert_eq!((p.bar.icon, p.tray_icon), (GOLD.light2, GOLD.light2));
        // A light DWMend on a dark taskbar: the bar's icon goes dark, the
        // tray's stays light.
        let p = resolve(&cfg("[theme]\nmode = \"light\"\n"), &system(false));
        assert_eq!((p.bar.icon, p.tray_icon), (GOLD.dark1, GOLD.light2));
        let p = resolve(&cfg("[bar.colors]\nicon = \"#FF0000\"\n"), &system(true));
        assert_eq!((p.bar.icon, p.tray_icon), (rgb(0xFF, 0, 0), GOLD.dark1));
    }

    #[test]
    fn colours_set_in_the_config_win_and_text_follows_them() {
        let c = cfg(r##"
            [general]
            focused_border_color = "#FF0000"
            [bar.colors]
            active_bg = "#000080"
            "##);
        let p = resolve(&c, &system(false));
        assert_eq!(p.border, rgb(0xFF, 0, 0));
        assert_eq!(p.peek_highlight, rgb(0xFF, 0, 0), "follows the border");
        assert_eq!(p.bar.active_bg, rgb(0, 0, 0x80));
        assert_eq!(p.bar.active_fg, WHITE);
        // Unset ones still follow the theme.
        assert_eq!(p.bar.background, rgb(0x1C, 0x1C, 0x1C));
    }

    #[test]
    fn the_old_shipped_colours_follow_the_theme() {
        let c = cfg(r##"
            [general]
            focused_border_color = "#4fc3f7"
            [bar.colors]
            background = "#1E1E2E"
            foreground = "#C0C0C1"
            "##);
        let p = resolve(&c, &system(false));
        assert_eq!(p.border, GOLD.light2);
        assert_eq!(p.bar.background, rgb(0x1C, 0x1C, 0x1C));
        assert_eq!(
            p.bar.foreground,
            rgb(0xC0, 0xC0, 0xC1),
            "not an old default"
        );
    }

    #[test]
    fn high_contrast_uses_the_system_colours() {
        let hc = HighContrastColors {
            window: rgb(0, 0, 0),
            window_text: rgb(0xFF, 0xFF, 0),
            highlight: rgb(0, 0xFF, 0xFF),
            highlight_text: rgb(0, 0, 0),
            gray_text: rgb(0x80, 0x80, 0x80),
        };
        let mut sys = system(false);
        sys.high_contrast = Some(hc);
        let p = resolve(&cfg(""), &sys);
        assert_eq!(p.bar.background, hc.window);
        assert_eq!(p.bar.foreground, hc.window_text);
        assert_eq!(p.bar.active_bg, hc.highlight);
        assert_eq!(p.bar.active_fg, hc.highlight_text);
        assert_eq!(p.border, hc.highlight);
        assert_eq!(
            (p.toast.error_bg, p.toast.error_fg),
            (hc.window, hc.window_text)
        );
        assert_eq!(
            (p.toast.info_bg, p.toast.info_fg),
            (hc.window, hc.window_text)
        );
        // Attention is inverted, so it differs from the active pill.
        assert_eq!(
            (p.bar.attention, p.bar.attention_fg),
            (hc.window_text, hc.window)
        );
    }
}
