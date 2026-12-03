//! Subcommand handlers that don't need the full daemon — IPC client
//! helpers (`dwmend cmd …`, `dwmend query …`), `dwmend autostart`,
//! `dwmend config check`, and the `help` printer.

use crate::autostart;
use crate::config::{self, Config};
use crate::hotkey::HotkeyRouter;
use color_eyre::Result;
use std::path::PathBuf;

/// `dwmend --version`.
pub fn print_version() {
    println!("dwmend {}", env!("CARGO_PKG_VERSION"));
}

/// Handle `dwmend config check [PATH]`: load the config (the user's, unless
/// a path is given) and report every problem the daemon would hit. Exits
/// non-zero if there are any.
pub fn run_config(action: &str, path: Option<&str>) -> Result<()> {
    if action != "check" {
        eprintln!("dwmend config: unknown action `{action}` (try `dwmend config check [PATH]`)");
        std::process::exit(2);
    }
    let path = match path {
        Some(p) => PathBuf::from(p),
        None => config::default_path()?,
    };
    let problems = match Config::load(&path) {
        Ok(cfg) => config_problems(&cfg),
        Err(e) => vec![e.to_string()],
    };
    if problems.is_empty() {
        println!("{}: OK", path.display());
        return Ok(());
    }
    eprintln!("{}: {} problem(s)", path.display(), problems.len());
    for p in &problems {
        eprintln!("  - {p}");
    }
    std::process::exit(1);
}

/// Everything wrong with a parsed config: rules that don't compile,
/// keybindings that don't parse, and colours that aren't `#RRGGBB`. The
/// daemon skips a bad binding and replaces a bad colour with its default,
/// so these would otherwise only show up in the log.
pub fn config_problems(cfg: &Config) -> Vec<String> {
    let mut problems = Vec::new();
    if let Err(e) = cfg.compile_rules() {
        problems.push(format!("rules: {e}"));
    }
    let (_, mut binding_errors) = HotkeyRouter::build(&cfg.keybindings);
    binding_errors.sort();
    problems.extend(
        binding_errors
            .into_iter()
            .map(|e| format!("keybindings: {e}")),
    );

    let bar = &cfg.bar.colors;
    let toast = &cfg.notifications.colors;
    let peek = &cfg.peek;
    let colors = [
        (
            "general.focused_border_color",
            &cfg.general.focused_border_color,
        ),
        ("bar.colors.background", &bar.background),
        ("bar.colors.foreground", &bar.foreground),
        ("bar.colors.active_bg", &bar.active_bg),
        ("bar.colors.active_fg", &bar.active_fg),
        ("bar.colors.visible_outline", &bar.visible_outline),
        ("bar.colors.dim_fg", &bar.dim_fg),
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
        // An empty peek highlight means "follow focused_border_color".
        if name == "peek.highlight" && value.is_empty() {
            continue;
        }
        if let Err(e) = config::parse_border_color(value) {
            problems.push(format!("{name} = \"{value}\": {e}"));
        }
    }
    problems
}

/// `dwmend cmd <action string>` — send a single command to the running
/// daemon via the named pipe and print the JSON response. Action grammar
/// is the same as the `[keybindings]` config section.
pub fn run_cmd(action: &str) -> Result<()> {
    let action = action.trim();
    if action.is_empty() {
        eprintln!("dwmend cmd: missing action (e.g. `dwmend cmd \"focus left\"`)");
        std::process::exit(2);
    }
    let req = serde_json::json!({ "kind": "cmd", "action": action });
    let resp = dwmend_platform::ipc::client_send(&req.to_string())?;
    print_response(&resp)
}

/// `dwmend query <topic>` — ask the daemon for a JSON snapshot.
/// Topics: `state`, `monitors`, `workspaces`, `focused`, `ping`.
pub fn run_query(topic: &str) -> Result<()> {
    let topic = topic.trim();
    if topic.is_empty() {
        eprintln!("dwmend query: missing topic (state | monitors | workspaces | focused | ping)");
        std::process::exit(2);
    }
    let req = serde_json::json!({ "kind": "query", "topic": topic });
    let resp = dwmend_platform::ipc::client_send(&req.to_string())?;
    print_response(&resp)
}

/// Pretty-print a JSON response and exit non-zero if the daemon reported
/// `ok = false`.
fn print_response(resp: &str) -> Result<()> {
    let parsed: serde_json::Value =
        serde_json::from_str(resp.trim()).unwrap_or(serde_json::Value::String(resp.into()));
    let pretty = serde_json::to_string_pretty(&parsed).unwrap_or_else(|_| resp.to_string());
    println!("{pretty}");
    if parsed.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        std::process::exit(1);
    }
    Ok(())
}

/// Handle `dwmend autostart {enable|disable|status}`.
///
/// Writes / reads / clears an HKCU Run entry pointing at the currently
/// running `dwmend.exe`. Per-user means no elevation; uninstalling is one
/// `dwmend autostart disable` away.
pub fn run_autostart(action: &str) -> Result<()> {
    match action {
        "enable" | "on" => {
            let path = autostart::enable()?;
            println!("autostart enabled: {}", path.display());
            Ok(())
        }
        "disable" | "off" => {
            autostart::disable()?;
            println!("autostart disabled");
            Ok(())
        }
        "status" | "" => {
            match autostart::status()? {
                Some(path) => println!("autostart enabled: {}", path.display()),
                None => println!("autostart disabled"),
            }
            Ok(())
        }
        other => {
            eprintln!("dwmend autostart: unknown action `{other}` (try enable | disable | status)");
            std::process::exit(2);
        }
    }
}

pub fn print_help() {
    println!(
        "dwmend — Windows 11 tiling window manager\n\n\
        USAGE:\n  \
            dwmend                       Run the daemon (default). dwmend.exe has no console window;\n  \
                                         dwmendc.exe runs it in the foreground with live logs.\n  \
            dwmend dryrun                Print what DWMend would manage without moving any.\n  \
            dwmend restore               Restore visibility of windows DWMend hid before a crash.\n  \
            dwmend cmd \"<action>\"       Send a command to the running daemon (e.g. \"focus left\").\n  \
            dwmend query <topic>         Print daemon state as JSON (state|monitors|workspaces|focused|ping).\n  \
            dwmend autostart enable      Register DWMend to launch on sign-in (HKCU Run key).\n  \
            dwmend autostart disable     Remove the autostart entry.\n  \
            dwmend autostart status      Show whether autostart is enabled.\n  \
            dwmend config check [PATH]   Check the config (default: %APPDATA%\\dwmend\\config.toml).\n  \
            dwmend --version             Print the version.\n  \
            dwmend help                  Show this message.\n\n\
        In terminals and scripts, use dwmendc.exe: it is the console build, so the\n\
        shell waits for it, sees its exit code and can pipe its output.\n"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_config_has_no_problems() {
        assert_eq!(
            config_problems(&Config::builtin_default()),
            Vec::<String>::new()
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
        let problems = config_problems(&cfg);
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
}
