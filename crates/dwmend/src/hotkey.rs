//! Hotkey table & action-string parsing.
//!
//! Two domains live here:
//! * Parsing "SUPER+SHIFT+H" → `(Mods, VK)` plus "focus left" → `Command`.
//! * Building the `HotkeyTable` consumed by `dwmend_platform::keyboard::start`.

use crate::commands::{Command, PeekScope, WorkspaceTarget};
use crate::ids::WorkspaceId;
use color_eyre::Result;
use color_eyre::eyre::eyre;
use dwmend_platform::Direction;
use dwmend_platform::keyboard::{Binding, Combo, HotkeyId, HotkeyTable, Mods};
use std::collections::HashMap;

/// Owning side of the hotkey table: maps the integer `HotkeyId` produced by
/// the platform thread back to the `Command` the daemon should run.
///
/// The table is consumed by value at start-up. Config reload throws this
/// router away and constructs a new one — see `main.rs` for the dance.
pub struct HotkeyRouter {
    pub id_to_command: HashMap<HotkeyId, Command>,
    pub table: HotkeyTable,
    /// Each combo as the user wrote it, for messages.
    combo_names: HashMap<Combo, String>,
}

/// Action string that removes a binding, e.g. `"ALT+F" = "none"`.
pub const UNBIND: &str = "none";

impl HotkeyRouter {
    /// Build the router for a config: its `[keybindings]` layered over the
    /// built-in defaults, with `$mod` expanded to `[general] mod`. Returns
    /// the router alongside every binding problem (each one is skipped; the
    /// rest still register).
    pub fn for_config(cfg: &crate::config::Config) -> (Self, Vec<String>) {
        Self::from_layers(
            crate::config::default_keybindings(),
            &cfg.keybindings,
            &cfg.general.modifier,
        )
    }

    /// Build a router from a base table and a user table layered over it.
    /// Entries are matched by the key combo they resolve to, so `ALT+H`
    /// overrides `$mod+H` when `modifier` is `ALT`. A user action of
    /// [`UNBIND`] removes the combo.
    pub fn from_layers(
        defaults: &HashMap<String, String>,
        user: &HashMap<String, String>,
        modifier: &str,
    ) -> (Self, Vec<String>) {
        let mut errors = Vec::new();
        // Combo -> (name as written with `$mod` expanded, command).
        let mut resolved: HashMap<Combo, (String, Command)> = HashMap::new();

        // Sorted so problems are reported, and duplicates resolved, the same
        // way every time.
        let mut base: Vec<_> = defaults.iter().collect();
        base.sort();
        for (combo, action) in base {
            match parse_binding(combo, action, modifier) {
                Ok((key, name, cmd)) => {
                    resolved.insert(key, (name, cmd));
                }
                Err(e) => errors.push(e),
            }
        }

        let mut overrides: Vec<_> = user.iter().collect();
        overrides.sort();
        let mut seen: HashMap<Combo, &str> = HashMap::new();
        for (combo, action) in overrides {
            let key = match parse_combo_with_mod(combo, modifier) {
                Ok((key, _)) => key,
                Err(e) => {
                    errors.push(format!("{combo} = {action} → {e}"));
                    continue;
                }
            };
            if let Some(first) = seen.get(&key) {
                errors.push(format!(
                    "{combo} = {action} → same key combo as `{first}`, which is used instead"
                ));
                continue;
            }
            seen.insert(key, combo);
            if action.trim().eq_ignore_ascii_case(UNBIND) {
                resolved.remove(&key);
                continue;
            }
            match parse_binding(combo, action, modifier) {
                Ok((key, name, cmd)) => {
                    resolved.insert(key, (name, cmd));
                }
                Err(e) => errors.push(e),
            }
        }

        let mut table = HotkeyTable::new();
        let mut id_to_command = HashMap::new();
        let mut combo_names = HashMap::new();
        for (next_id, (key, (name, cmd))) in (1..).zip(resolved) {
            let id = HotkeyId(next_id);
            let repeat = cmd.repeats_when_held();
            table.insert(key, Binding { id, repeat });
            id_to_command.insert(id, cmd);
            combo_names.insert(key, name);
        }

        (
            Self {
                id_to_command,
                table,
                combo_names,
            },
            errors,
        )
    }

    /// One-line warning naming the hotkeys that failed to register, as the
    /// user wrote them, or `None` if they all registered.
    pub fn registration_failure_message(&self, failed: &[Combo]) -> Option<String> {
        let mut names: Vec<String> = failed
            .iter()
            .map(|combo| {
                self.combo_names
                    .get(combo)
                    .cloned()
                    .unwrap_or_else(|| format!("{:?}+{:#x}", combo.0, combo.1))
            })
            .collect();
        names.sort();
        match names.as_slice() {
            [] => None,
            [one] => Some(format!("Hotkey in use elsewhere: {one}")),
            many => Some(format!(
                "{} hotkeys in use elsewhere: {}",
                many.len(),
                many.join(", ")
            )),
        }
    }

    pub fn command_for(&self, id: HotkeyId) -> Option<Command> {
        self.id_to_command.get(&id).cloned()
    }

    /// The bindings to register for the current pause state. While paused
    /// only the ones that control DWMend itself stay registered, so every
    /// other combo (Alt+F, Alt+Enter, ...) reaches the focused app again.
    pub fn active_table(&self, paused: bool) -> HotkeyTable {
        if !paused {
            return self.table.clone();
        }
        self.table
            .iter()
            .filter(|(_, binding)| {
                self.id_to_command
                    .get(&binding.id)
                    .is_some_and(Command::allowed_while_paused)
            })
            .map(|(combo, binding)| (*combo, *binding))
            .collect()
    }
}

// ---- peek keys -------------------------------------------------------------

/// Ids for [`peek_keys`], well clear of the router's (which count from 1).
const PEEK_KEY_ID_BASE: u32 = 0xF000_0000;

/// The plain keys peek takes while it's open, and what each one does.
fn peek_key_commands() -> [(Combo, Command); 8] {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
    };
    let none = Mods::empty();
    [
        ((none, VK_ESCAPE.0), Command::PeekDismiss),
        ((none, VK_RETURN.0), Command::PeekConfirm),
        ((none, VK_LEFT.0), Command::PeekNavigate(Direction::Left)),
        ((none, VK_RIGHT.0), Command::PeekNavigate(Direction::Right)),
        ((none, VK_UP.0), Command::PeekNavigate(Direction::Up)),
        ((none, VK_DOWN.0), Command::PeekNavigate(Direction::Down)),
        ((none, VK_TAB.0), Command::PeekCycle(1)),
        ((Mods::SHIFT, VK_TAB.0), Command::PeekCycle(-1)),
    ]
}

/// The hotkeys to register while peek is open.
pub fn peek_keys() -> Vec<(Combo, Binding)> {
    (PEEK_KEY_ID_BASE..)
        .zip(peek_key_commands())
        .map(|(id, (combo, cmd))| {
            let repeat = cmd.repeats_when_held();
            (
                combo,
                Binding {
                    id: HotkeyId(id),
                    repeat,
                },
            )
        })
        .collect()
}

/// The command for one of [`peek_keys`], or `None` for any other id.
pub fn peek_key_command(id: HotkeyId) -> Option<Command> {
    let i = id.0.checked_sub(PEEK_KEY_ID_BASE)? as usize;
    peek_key_commands().into_iter().nth(i).map(|(_, cmd)| cmd)
}

// ---- combo parser ----------------------------------------------------------

/// Parse "MOD1+MOD2+...+KEY" → (Mods, VK). Case-insensitive.
pub fn parse_combo(s: &str) -> Result<Combo> {
    let mut mods = Mods::empty();
    let mut vk: Option<u16> = None;
    for part in s.split('+').map(str::trim) {
        if part.is_empty() {
            return Err(eyre!("empty token in `{s}`"));
        }
        match part.to_ascii_uppercase().as_str() {
            "SUPER" | "WIN" | "META" => mods |= Mods::SUPER,
            "CTRL" | "CONTROL" => mods |= Mods::CTRL,
            "ALT" => mods |= Mods::ALT,
            "SHIFT" => mods |= Mods::SHIFT,
            key => {
                if vk.is_some() {
                    return Err(eyre!("more than one non-modifier key in `{s}`"));
                }
                vk = Some(name_to_vk(key).ok_or_else(|| eyre!("unknown key `{key}`"))?);
            }
        }
    }
    let vk = vk.ok_or_else(|| eyre!("no key found in `{s}`"))?;
    Ok((mods, vk))
}

/// Parse a modifier-only string such as `"ALT"` or `"SUPER+SHIFT"`: the
/// value of `[general] mod`.
pub fn parse_modifiers(s: &str) -> Result<Mods> {
    let mut mods = Mods::empty();
    for part in s.split('+').map(str::trim) {
        mods |= match part.to_ascii_uppercase().as_str() {
            "SUPER" | "WIN" | "META" => Mods::SUPER,
            "CTRL" | "CONTROL" => Mods::CTRL,
            "ALT" => Mods::ALT,
            "SHIFT" => Mods::SHIFT,
            "" => return Err(eyre!("`{s}` must name at least one modifier")),
            other => return Err(eyre!("`{other}` in `{s}` isn't a modifier")),
        };
    }
    Ok(mods)
}

/// Parse a combo that may use `$mod`, which stands for `modifier`. Returns
/// the combo and its name with `$mod` expanded, for messages.
pub fn parse_combo_with_mod(s: &str, modifier: &str) -> Result<(Combo, String)> {
    let expanded = s
        .split('+')
        .map(|part| {
            if part.trim().eq_ignore_ascii_case("$mod") {
                modifier.trim()
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("+");
    Ok((parse_combo(&expanded)?, expanded))
}

/// Parse one `"combo" = "action"` entry.
fn parse_binding(
    combo: &str,
    action: &str,
    modifier: &str,
) -> std::result::Result<(Combo, String, Command), String> {
    let parsed = (|| {
        let (key, name) = parse_combo_with_mod(combo, modifier)?;
        Ok::<_, color_eyre::Report>((key, name, parse_action(action)?))
    })();
    parsed.map_err(|e| format!("{combo} = {action} → {e}"))
}

/// Map a key NAME (already uppercased) to a Win32 VK code.
fn name_to_vk(name: &str) -> Option<u16> {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let vk = match name {
        // Letters
        "A" => VK_A,
        "B" => VK_B,
        "C" => VK_C,
        "D" => VK_D,
        "E" => VK_E,
        "F" => VK_F,
        "G" => VK_G,
        "H" => VK_H,
        "I" => VK_I,
        "J" => VK_J,
        "K" => VK_K,
        "L" => VK_L,
        "M" => VK_M,
        "N" => VK_N,
        "O" => VK_O,
        "P" => VK_P,
        "Q" => VK_Q,
        "R" => VK_R,
        "S" => VK_S,
        "T" => VK_T,
        "U" => VK_U,
        "V" => VK_V,
        "W" => VK_W,
        "X" => VK_X,
        "Y" => VK_Y,
        "Z" => VK_Z,
        // Digits (top row)
        "0" => VK_0,
        "1" => VK_1,
        "2" => VK_2,
        "3" => VK_3,
        "4" => VK_4,
        "5" => VK_5,
        "6" => VK_6,
        "7" => VK_7,
        "8" => VK_8,
        "9" => VK_9,
        // Function keys
        "F1" => VK_F1,
        "F2" => VK_F2,
        "F3" => VK_F3,
        "F4" => VK_F4,
        "F5" => VK_F5,
        "F6" => VK_F6,
        "F7" => VK_F7,
        "F8" => VK_F8,
        "F9" => VK_F9,
        "F10" => VK_F10,
        "F11" => VK_F11,
        "F12" => VK_F12,
        // Arrows
        "LEFT" => VK_LEFT,
        "RIGHT" => VK_RIGHT,
        "UP" => VK_UP,
        "DOWN" => VK_DOWN,
        // Special
        "SPACE" => VK_SPACE,
        "ENTER" | "RETURN" => VK_RETURN,
        "TAB" => VK_TAB,
        "ESC" | "ESCAPE" => VK_ESCAPE,
        "BACKSPACE" => VK_BACK,
        "DELETE" | "DEL" => VK_DELETE,
        "HOME" => VK_HOME,
        "END" => VK_END,
        "PAGEUP" | "PGUP" => VK_PRIOR,
        "PAGEDOWN" | "PGDN" => VK_NEXT,
        // Punctuation (US layout)
        "COMMA" | "," => VK_OEM_COMMA,
        "PERIOD" | "." => VK_OEM_PERIOD,
        "MINUS" | "-" => VK_OEM_MINUS,
        "PLUS" | "+" | "=" => VK_OEM_PLUS,
        ";" => VK_OEM_1,
        "/" => VK_OEM_2,
        "`" => VK_OEM_3,
        "[" => VK_OEM_4,
        "\\" => VK_OEM_5,
        "]" => VK_OEM_6,
        "'" => VK_OEM_7,
        _ => return None,
    };
    Some(vk.0)
}

// ---- action parser ---------------------------------------------------------

pub fn parse_action(s: &str) -> Result<Command> {
    let mut parts = s.split_whitespace();
    let verb = parts.next().ok_or_else(|| eyre!("empty action"))?;
    match verb {
        "focus" => {
            let dir = parse_dir(parts.next())?;
            Ok(Command::FocusDirection(dir))
        }
        "move" => {
            let dir = parse_dir(parts.next())?;
            Ok(Command::MoveDirection(dir))
        }
        "resize" => {
            let dir = parse_dir(parts.next())?;
            let n: i32 = parts
                .next()
                .ok_or_else(|| eyre!("resize: missing delta"))?
                .parse()
                .map_err(|e| eyre!("resize: bad delta: {e}"))?;
            Ok(Command::Resize { dir, delta_px: n })
        }
        "workspace" => Ok(Command::SwitchWorkspace(parse_workspace_target(
            verb,
            parts.next(),
        )?)),
        "move_to_workspace" => Ok(Command::MoveFocusedToWorkspace(parse_workspace_target(
            verb,
            parts.next(),
        )?)),
        "send_to_workspace" => Ok(Command::SendFocusedToWorkspace(parse_workspace_target(
            verb,
            parts.next(),
        )?)),
        "focus_monitor" => {
            let dir = parse_dir(parts.next())?;
            Ok(Command::FocusMonitor(dir))
        }
        "move_to_monitor" => Ok(Command::MoveToMonitor(parse_dir(parts.next())?)),
        "toggle_float" => Ok(Command::ToggleFloat),
        "toggle_monocle" => Ok(Command::ToggleMonocle),
        "toggle_fullscreen" => Ok(Command::ToggleFullscreen),
        "toggle_stack" => Ok(Command::ToggleStack),
        "toggle_layout" => Ok(Command::ToggleLayoutMode),
        "toggle_split" => Ok(Command::ToggleSplit),
        "balance" => Ok(Command::Balance),
        "stack_swallow" => {
            let dir = parse_dir(parts.next())?;
            Ok(Command::StackSwallow(dir))
        }
        "stack_pop" => Ok(Command::StackPop),
        "focus_stack_next" => Ok(Command::FocusStackNext),
        "focus_stack_prev" => Ok(Command::FocusStackPrev),
        "close" => Ok(Command::CloseFocused),
        "toggle_pause" => Ok(Command::TogglePause),
        "reload_config" => Ok(Command::ReloadConfig),
        "quit" => Ok(Command::Quit),
        "peek_toggle" => match parts.next() {
            None => Ok(Command::PeekToggle(PeekScope::Workspace)),
            Some("all") => Ok(Command::PeekToggle(PeekScope::All)),
            Some(other) => Err(eyre!(
                "peek_toggle: expected `all` or nothing, got `{other}`"
            )),
        },
        "peek_confirm" => Ok(Command::PeekConfirm),
        "notify" => {
            // Grammar: `notify <level> <text...>`. The level is one
            // word; the text is everything after — we can't lean on
            // `split_whitespace` because user messages routinely
            // contain spaces ("Build complete in 3.2s").
            //
            // Re-find the level + text by peeling the first two tokens
            // off `s` directly. The first token is `notify` itself,
            // already consumed via `verb`.
            let after_verb = s
                .trim_start()
                .strip_prefix("notify")
                .unwrap_or("")
                .trim_start();
            let (level_tok, text) = match after_verb.find(char::is_whitespace) {
                Some(i) => (&after_verb[..i], after_verb[i..].trim()),
                None => (after_verb, ""),
            };
            if level_tok.is_empty() {
                return Err(eyre!("notify: missing level (info|warn|error)"));
            }
            let level = match level_tok.to_ascii_lowercase().as_str() {
                "info" => crate::ui::toast::ToastLevel::Info,
                "warn" | "warning" => crate::ui::toast::ToastLevel::Warn,
                "error" | "err" => crate::ui::toast::ToastLevel::Error,
                other => return Err(eyre!("notify: unknown level `{other}`")),
            };
            if text.is_empty() {
                return Err(eyre!("notify: missing message text"));
            }
            // Strip surrounding single or double quotes — lets users
            // write `cmd "notify info 'Hello world'"` from PowerShell
            // without the quotes leaking into the toast.
            let trimmed = text.trim_matches(|c: char| c == '"' || c == '\'');
            Ok(Command::Notify(level, trimmed.to_string()))
        }
        other => Err(eyre!("unknown action `{other}`")),
    }
}

/// A workspace verb's argument: a number, `next`, `prev` or `back_and_forth`.
fn parse_workspace_target(verb: &str, tok: Option<&str>) -> Result<WorkspaceTarget> {
    let tok = tok.ok_or_else(|| eyre!("{verb}: missing N, next, prev or back_and_forth"))?;
    Ok(match tok.to_ascii_lowercase().as_str() {
        "next" => WorkspaceTarget::Next,
        "prev" => WorkspaceTarget::Prev,
        "back_and_forth" => WorkspaceTarget::BackAndForth,
        _ => WorkspaceTarget::Number(WorkspaceId(
            tok.parse().map_err(|e| eyre!("{verb}: bad N: {e}"))?,
        )),
    })
}

fn parse_dir(tok: Option<&str>) -> Result<Direction> {
    match tok.map(str::to_ascii_lowercase).as_deref() {
        Some("left") => Ok(Direction::Left),
        Some("right") => Ok(Direction::Right),
        Some("up") => Ok(Direction::Up),
        Some("down") => Ok(Direction::Down),
        Some(other) => Err(eyre!("unknown direction `{other}`")),
        None => Err(eyre!("missing direction")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_H, VK_LEFT};

    #[test]
    fn parse_super_h() {
        let (m, vk) = parse_combo("SUPER+H").unwrap();
        assert!(m.contains(Mods::SUPER));
        assert_eq!(vk, VK_H.0);
    }

    #[test]
    fn parse_alt_shift_ctrl_combo() {
        let (m, vk) = parse_combo("ALT+SHIFT+CTRL+F4").unwrap();
        assert!(m.contains(Mods::ALT));
        assert!(m.contains(Mods::SHIFT));
        assert!(m.contains(Mods::CTRL));
        assert_eq!(vk, VK_F4.0);
    }

    #[test]
    fn parse_combo_is_case_insensitive() {
        let a = parse_combo("alt+h").unwrap();
        let b = parse_combo("ALT+H").unwrap();
        let c = parse_combo("Alt+h").unwrap();
        assert_eq!(a, b);
        assert_eq!(b, c);
    }

    #[test]
    fn parse_combo_aliases() {
        // SUPER == WIN == META, CTRL == CONTROL, ENTER == RETURN.
        let win = parse_combo("WIN+LEFT").unwrap();
        let meta = parse_combo("META+LEFT").unwrap();
        let sup = parse_combo("SUPER+LEFT").unwrap();
        assert_eq!(win, meta);
        assert_eq!(meta, sup);
        assert_eq!(sup.1, VK_LEFT.0);
        assert_eq!(
            parse_combo("CTRL+H").unwrap(),
            parse_combo("CONTROL+H").unwrap()
        );
    }

    #[test]
    fn parse_combo_rejects_empty_token() {
        assert!(parse_combo("ALT++H").is_err());
    }

    #[test]
    fn parse_combo_rejects_two_non_modifiers() {
        // "ALT+H+J" is ambiguous: which is the trigger key?
        assert!(parse_combo("ALT+H+J").is_err());
    }

    #[test]
    fn parse_combo_rejects_no_key() {
        // Modifiers only — no actual key to bind.
        assert!(parse_combo("ALT+SHIFT").is_err());
    }

    #[test]
    fn parse_combo_rejects_unknown_key() {
        assert!(parse_combo("ALT+BLARGH").is_err());
    }

    #[test]
    fn parse_workspace_action() {
        match parse_action("workspace 3").unwrap() {
            Command::SwitchWorkspace(WorkspaceTarget::Number(WorkspaceId(3))) => {}
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn parse_move_to_workspace_action() {
        match parse_action("move_to_workspace 10").unwrap() {
            Command::MoveFocusedToWorkspace(WorkspaceTarget::Number(WorkspaceId(10))) => {}
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn parse_send_to_workspace_action() {
        match parse_action("send_to_workspace 3").unwrap() {
            Command::SendFocusedToWorkspace(WorkspaceTarget::Number(WorkspaceId(3))) => {}
            other => panic!("got {other:?}"),
        }
        assert!(parse_action("send_to_workspace").is_err());
        assert!(parse_action("send_to_workspace three").is_err());
    }

    #[test]
    fn parse_relative_workspace_targets() {
        match parse_action("workspace back_and_forth").unwrap() {
            Command::SwitchWorkspace(WorkspaceTarget::BackAndForth) => {}
            other => panic!("got {other:?}"),
        }
        match parse_action("move_to_workspace NEXT").unwrap() {
            Command::MoveFocusedToWorkspace(WorkspaceTarget::Next) => {}
            other => panic!("got {other:?}"),
        }
        match parse_action("send_to_workspace prev").unwrap() {
            Command::SendFocusedToWorkspace(WorkspaceTarget::Prev) => {}
            other => panic!("got {other:?}"),
        }
        assert!(parse_action("workspace previous").is_err());
    }

    #[test]
    fn parse_resize_action() {
        match parse_action("resize left 64").unwrap() {
            Command::Resize {
                dir: Direction::Left,
                delta_px: 64,
            } => {}
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn parse_focus_monitor_action() {
        match parse_action("focus_monitor right").unwrap() {
            Command::FocusMonitor(Direction::Right) => {}
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn parse_singleton_actions() {
        assert!(matches!(
            parse_action("toggle_float").unwrap(),
            Command::ToggleFloat
        ));
        assert!(matches!(
            parse_action("toggle_monocle").unwrap(),
            Command::ToggleMonocle
        ));
        assert!(matches!(
            parse_action("toggle_fullscreen").unwrap(),
            Command::ToggleFullscreen
        ));
        assert!(matches!(
            parse_action("close").unwrap(),
            Command::CloseFocused
        ));
        assert!(matches!(
            parse_action("toggle_pause").unwrap(),
            Command::TogglePause
        ));
        assert!(matches!(parse_action("quit").unwrap(), Command::Quit));
        assert!(matches!(
            parse_action("reload_config").unwrap(),
            Command::ReloadConfig
        ));
    }

    #[test]
    fn parse_action_errors_on_empty() {
        assert!(parse_action("").is_err());
    }

    #[test]
    fn parse_action_errors_on_unknown_verb() {
        assert!(parse_action("teleport left").is_err());
    }

    #[test]
    fn parse_invalid_direction_errors() {
        assert!(parse_action("focus diagonal").is_err());
    }

    #[test]
    fn parse_resize_errors_on_missing_pixels() {
        assert!(parse_action("resize left").is_err());
    }

    #[test]
    fn parse_workspace_errors_on_missing_number() {
        assert!(parse_action("workspace").is_err());
    }

    #[test]
    fn parse_notify_basic() {
        match parse_action("notify info Hello there").unwrap() {
            Command::Notify(crate::ui::toast::ToastLevel::Info, text) => {
                assert_eq!(text, "Hello there");
            }
            other => panic!("expected Notify(Info, ...), got {other:?}"),
        }
    }

    #[test]
    fn parse_notify_strips_quotes() {
        match parse_action(r#"notify warn "Build broken""#).unwrap() {
            Command::Notify(crate::ui::toast::ToastLevel::Warn, text) => {
                assert_eq!(text, "Build broken");
            }
            other => panic!("expected Notify(Warn, ...), got {other:?}"),
        }
    }

    #[test]
    fn parse_notify_levels_are_case_insensitive() {
        let a = parse_action("notify INFO hi").unwrap();
        let b = parse_action("notify info hi").unwrap();
        let c = parse_action("notify Warning hi").unwrap();
        assert!(matches!(
            a,
            Command::Notify(crate::ui::toast::ToastLevel::Info, _)
        ));
        assert!(matches!(
            b,
            Command::Notify(crate::ui::toast::ToastLevel::Info, _)
        ));
        assert!(matches!(
            c,
            Command::Notify(crate::ui::toast::ToastLevel::Warn, _)
        ));
    }

    #[test]
    fn parse_notify_rejects_unknown_level() {
        assert!(parse_action("notify oops some text").is_err());
    }

    #[test]
    fn parse_notify_rejects_missing_text() {
        assert!(parse_action("notify info").is_err());
    }

    #[test]
    fn parse_peek_actions() {
        assert!(matches!(
            parse_action("peek_toggle").unwrap(),
            Command::PeekToggle(PeekScope::Workspace)
        ));
        assert!(matches!(
            parse_action("peek_toggle all").unwrap(),
            Command::PeekToggle(PeekScope::All)
        ));
        assert!(parse_action("peek_toggle everything").is_err());
        assert!(matches!(
            parse_action("peek_confirm").unwrap(),
            Command::PeekConfirm
        ));
    }

    #[test]
    fn peek_keys_map_back_to_their_commands() {
        let keys = peek_keys();
        let binding = |vk: u16, mods: Mods| keys.iter().find(|(c, _)| *c == (mods, vk)).unwrap().1;
        let command = |vk: u16, mods: Mods| peek_key_command(binding(vk, mods).id).unwrap();
        assert!(matches!(command(0x1B, Mods::empty()), Command::PeekDismiss));
        assert!(matches!(
            command(0x26, Mods::empty()),
            Command::PeekNavigate(Direction::Up)
        ));
        assert!(matches!(command(0x09, Mods::SHIFT), Command::PeekCycle(-1)));
        // Router ids aren't peek keys.
        assert!(peek_key_command(HotkeyId(1)).is_none());
        assert!(peek_key_command(HotkeyId(PEEK_KEY_ID_BASE + 8)).is_none());
        // Holding an arrow or Tab keeps stepping; Esc and Enter act once.
        assert!(binding(0x26, Mods::empty()).repeat);
        assert!(binding(0x09, Mods::SHIFT).repeat);
        assert!(!binding(0x1B, Mods::empty()).repeat);
        assert!(!binding(0x0D, Mods::empty()).repeat);
    }

    #[test]
    fn stepping_moving_and_resizing_repeat_while_held() {
        let bindings = table(&[
            ("ALT+H", "focus left"),
            ("ALT+SHIFT+H", "move left"),
            ("ALT+CTRL+H", "resize left 32"),
            ("ALT+]", "focus_stack_next"),
            ("ALT+W", "close"),
            ("ALT+1", "workspace 1"),
        ]);
        let (router, errors) = HotkeyRouter::from_layers(&HashMap::new(), &bindings, "ALT");
        assert!(errors.is_empty(), "{errors:?}");
        let mut repeating: Vec<&str> = router
            .table
            .iter()
            .filter(|(_, b)| b.repeat)
            .map(|(combo, _)| router.combo_names[combo].as_str())
            .collect();
        repeating.sort();
        assert_eq!(repeating, ["ALT+CTRL+H", "ALT+H", "ALT+SHIFT+H", "ALT+]"]);
    }

    #[test]
    fn registration_failures_are_named_as_written() {
        let bindings: HashMap<String, String> = [
            ("Alt+Shift+R", "reload_config"),
            ("ALT+P", "toggle_pause"),
            ("ALT+F", "toggle_monocle"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let (router, _) = HotkeyRouter::from_layers(&HashMap::new(), &bindings, "ALT");
        let combo = |s: &str| parse_combo(s).unwrap();

        assert_eq!(router.registration_failure_message(&[]), None);
        assert_eq!(
            router
                .registration_failure_message(&[combo("ALT+SHIFT+R")])
                .as_deref(),
            Some("Hotkey in use elsewhere: Alt+Shift+R")
        );
        assert_eq!(
            router
                .registration_failure_message(&[combo("ALT+P"), combo("ALT+SHIFT+R")])
                .as_deref(),
            Some("2 hotkeys in use elsewhere: ALT+P, Alt+Shift+R")
        );
    }

    #[test]
    fn builtin_default_keybindings_all_parse() {
        let cfg = crate::config::Config::builtin_default();
        let (router, errors) = HotkeyRouter::for_config(&cfg);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(router.table.len(), cfg.keybindings.len());
    }

    fn table(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// The router's bindings as `name = command`, sorted.
    fn bound(router: &HotkeyRouter) -> Vec<String> {
        let mut out: Vec<String> = router
            .table
            .iter()
            .map(|(combo, binding)| {
                format!(
                    "{} = {:?}",
                    router.combo_names[combo],
                    router.command_for(binding.id).unwrap()
                )
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn user_bindings_layer_over_the_defaults_by_combo() {
        let defaults = table(&[
            ("$mod+H", "focus left"),
            ("$mod+F", "toggle_monocle"),
            ("$mod+SHIFT+Q", "quit"),
        ]);
        let user = table(&[
            ("alt+h", "focus right"),
            ("$mod+F", "none"),
            ("ALT+F1", "toggle_layout"),
        ]);
        let (router, errors) = HotkeyRouter::from_layers(&defaults, &user, "ALT");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            bound(&router),
            [
                "ALT+F1 = ToggleLayoutMode",
                "ALT+SHIFT+Q = Quit",
                "alt+h = FocusDirection(Right)",
            ]
        );
    }

    #[test]
    fn an_empty_user_table_keeps_every_default() {
        let defaults = table(&[("$mod+H", "focus left"), ("$mod+SHIFT+Q", "quit")]);
        let (router, errors) = HotkeyRouter::from_layers(&defaults, &HashMap::new(), "ALT");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(router.table.len(), 2);
    }

    #[test]
    fn mod_moves_the_default_bindings() {
        let defaults = table(&[("$mod+H", "focus left"), ("$mod+SHIFT+Q", "quit")]);
        let (router, _) = HotkeyRouter::from_layers(&defaults, &HashMap::new(), "SUPER+CTRL");
        assert_eq!(
            bound(&router),
            [
                "SUPER+CTRL+H = FocusDirection(Left)",
                "SUPER+CTRL+SHIFT+Q = Quit"
            ]
        );
        assert!(
            router
                .table
                .contains_key(&parse_combo("WIN+CTRL+H").unwrap())
        );
    }

    #[test]
    fn the_same_combo_twice_in_the_user_table_is_reported() {
        let user = table(&[("$mod+H", "focus left"), ("ALT+H", "focus right")]);
        let (router, errors) = HotkeyRouter::from_layers(&HashMap::new(), &user, "ALT");
        assert_eq!(bound(&router), ["ALT+H = FocusDirection(Left)"]);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].starts_with("ALT+H = focus right"),
            "{}",
            errors[0]
        );
        assert!(errors[0].contains("`$mod+H`"), "{}", errors[0]);
    }

    #[test]
    fn a_bad_override_keeps_the_default_and_is_reported() {
        let defaults = table(&[("$mod+H", "focus left")]);
        let user = table(&[("ALT+H", "focsu left"), ("ALT+NOPE", "quit")]);
        let (router, errors) = HotkeyRouter::from_layers(&defaults, &user, "ALT");
        assert_eq!(bound(&router), ["ALT+H = FocusDirection(Left)"]);
        assert_eq!(errors.len(), 2, "{errors:?}");
    }

    #[test]
    fn parse_modifiers_accepts_only_modifiers() {
        assert_eq!(parse_modifiers("alt").unwrap(), Mods::ALT);
        assert_eq!(
            parse_modifiers("SUPER + SHIFT").unwrap(),
            Mods::SUPER | Mods::SHIFT
        );
        assert!(parse_modifiers("").is_err());
        assert!(parse_modifiers("ALT+H").is_err());
        assert!(parse_modifiers("ALT+").is_err());
    }

    #[test]
    fn paused_table_keeps_only_daemon_control_bindings() {
        let bindings: HashMap<String, String> = [
            ("ALT+P", "toggle_pause"),
            ("ALT+SHIFT+R", "reload_config"),
            ("ALT+SHIFT+Q", "quit"),
            ("ALT+F", "toggle_monocle"),
            ("ALT+RETURN", "peek_confirm"),
            ("ALT+1", "workspace 1"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let (router, _) = HotkeyRouter::from_layers(&HashMap::new(), &bindings, "ALT");

        let paused = router.active_table(true);
        let mut kept: Vec<String> = paused
            .values()
            .map(|binding| format!("{:?}", router.command_for(binding.id).unwrap()))
            .collect();
        kept.sort();
        assert_eq!(kept, ["Quit", "ReloadConfig", "TogglePause"]);
        assert_eq!(router.active_table(false).len(), bindings.len());
    }
}
