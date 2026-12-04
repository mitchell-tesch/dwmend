//! Subcommand handlers that don't need the full daemon — IPC client
//! helpers (`dwmend cmd …`, `dwmend query …`), `dwmend autostart`,
//! `dwmend config check`, and the `help` printer.

use crate::autostart;
use crate::config::{self, Config};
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
        Ok(cfg) => cfg.problems(),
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

/// `dwmend subscribe [EVENT...]` — print the daemon's events, one JSON
/// object per line, until it quits. With no events named, prints them all.
pub fn run_subscribe(events: &[String]) -> Result<()> {
    let mut req = serde_json::json!({ "kind": "subscribe" });
    if !events.is_empty() {
        req["events"] = serde_json::json!(events);
    }
    let mut first = true;
    let mut refused = None;
    dwmend_platform::ipc::client_stream(&req.to_string(), |line| {
        if std::mem::take(&mut first) {
            let reply: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
            if reply.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                refused = Some(line.to_string());
                return false;
            }
            return true;
        }
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        // Stop once nothing is reading our output, e.g. `| Select -First 1`.
        writeln!(out, "{line}").and_then(|()| out.flush()).is_ok()
    })?;
    if let Some(reply) = refused {
        eprintln!("{reply}");
        std::process::exit(1);
    }
    Ok(())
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

/// Handle `dwmend autostart {enable|disable [--if-this]|status}`.
///
/// Writes / reads / clears an HKCU Run entry pointing at the currently
/// running `dwmend.exe`. Per-user means no elevation; uninstalling is one
/// `dwmend autostart disable` away.
pub fn run_autostart(action: &str, option: Option<&str>) -> Result<()> {
    match (action, option) {
        ("enable" | "on", None) => {
            let path = autostart::enable()?;
            println!("autostart enabled: {}", path.display());
            Ok(())
        }
        ("disable" | "off", Some("--if-this")) => {
            if autostart::disable_if_this()? {
                println!("autostart disabled");
            } else {
                println!("autostart left alone: it doesn't start this copy of DWMend");
            }
            Ok(())
        }
        ("disable" | "off", None) => {
            autostart::disable()?;
            println!("autostart disabled");
            Ok(())
        }
        ("status" | "", None) => {
            match autostart::status()? {
                Some(entry) if entry.switched_off => println!(
                    "autostart switched off in Task Manager or Settings: {} \
                     (`autostart enable` turns it back on)",
                    entry.path.display()
                ),
                Some(entry) => println!("autostart enabled: {}", entry.path.display()),
                None => println!("autostart disabled"),
            }
            Ok(())
        }
        (other, None) => {
            eprintln!("dwmend autostart: unknown action `{other}` (try enable | disable | status)");
            std::process::exit(2);
        }
        (other, Some(option)) => {
            eprintln!("dwmend autostart: `{other}` doesn't take `{option}`");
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
            dwmend subscribe [EVENT...]  Print events as JSON lines until DWMend quits (default: all).\n  \
            dwmend autostart enable      Register DWMend to launch on sign-in (HKCU Run key).\n  \
            dwmend autostart disable     Remove the autostart entry (--if-this: only if it\n  \
                                         starts this copy; the MSI uses it on uninstall).\n  \
            dwmend autostart status      Show whether autostart is enabled.\n  \
            dwmend config check [PATH]   Check the config (default: %APPDATA%\\dwmend\\config.toml,\n  \
                                         or %DWMEND_HOME%\\config.toml when DWMEND_HOME is set).\n  \
            dwmend --version             Print the version.\n  \
            dwmend help                  Show this message.\n\n\
        In terminals and scripts, use dwmendc.exe: it is the console build, so the\n\
        shell waits for it, sees its exit code and can pipe its output.\n"
    );
}
