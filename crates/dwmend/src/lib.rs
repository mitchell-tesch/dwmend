//! DWMend — Windows 11 tiling window manager (library crate).
//!
//! The `dwmend` (windowless) and `dwmendc` (console) binaries are thin
//! shims over [`run`]; everything else lives here so integration tests and
//! debug tooling can pull in pieces of the daemon without re-implementing
//! CLI dispatch.

pub mod autostart;
pub mod broadcast;
pub mod cli;
pub mod commands;
pub mod config;
pub mod daemon;
pub mod events;
pub mod filter;
pub mod hotkey;
pub mod ids;
pub mod ipc;
pub mod monitor;
pub mod reaper;
pub mod recovery;
pub mod runtime;
pub mod state;
pub mod theme;
pub mod ui;
pub mod watcher;
pub mod window;
pub mod workspace;

use color_eyre::Result;

/// Which executable is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frontend {
    /// `dwmend.exe`: no console window. The daemon runs invisibly; CLI
    /// subcommands print to the terminal they were started from, if any.
    Gui,
    /// `dwmendc.exe`: a normal console program for terminals and scripts.
    Console,
}

/// Top-level CLI dispatcher. Parses `std::env::args()` and routes to the
/// daemon, the IPC client subcommands, the recovery / dryrun / autostart
/// helpers, or the help printer.
///
/// Bootstrap order:
///  1. Attach to the parent terminal (windowless exe, subcommands only)
///  2. Install `color_eyre`
///  3. Initialise tracing (rolling file, plus stderr for the console exe)
///  4. Dispatch on the first positional argument
pub fn run(frontend: Frontend) -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let subcommand = args.first().map(|s| s.as_str()).unwrap_or("");
    let is_daemon = subcommand.is_empty();

    // The windowless exe has no console of its own. Borrow the terminal a
    // subcommand was typed in so its output is visible there.
    if frontend == Frontend::Gui && !is_daemon {
        runtime::attach_parent_console();
    }

    let result = dispatch_subcommand(frontend, subcommand, &args);
    if is_daemon
        && let Err(e) = &result
        && let Some(already) = e.downcast_ref::<daemon::AlreadyRunning>()
    {
        // The running copy has shown a toast if it answered.
        match frontend {
            Frontend::Gui if already.told_running_copy => return Ok(()),
            Frontend::Gui => {}
            Frontend::Console => {
                eprintln!("dwmend: DWMend is already running");
                std::process::exit(1);
            }
        }
    }
    if frontend == Frontend::Gui
        && is_daemon
        && let Err(e) = &result
    {
        // There's no console to print to, so make startup failures visible.
        runtime::show_error_dialog(&format!("DWMend couldn't start.\n\n{e}"));
    }
    result
}

fn dispatch_subcommand(frontend: Frontend, subcommand: &str, args: &[String]) -> Result<()> {
    color_eyre::install()?;
    let _guard = runtime::setup_tracing(frontend == Frontend::Console)?;

    let result = match subcommand {
        "" => daemon::run_daemon(),
        "restore" => recovery::run_restore(),
        "dryrun" => daemon::run_dryrun(),
        "autostart" => cli::run_autostart(
            args.get(1).map(|s| s.as_str()).unwrap_or(""),
            args.get(2).map(|s| s.as_str()),
        ),
        "cmd" => cli::run_cmd(&args[1..].join(" ")),
        "query" => cli::run_query(args.get(1).map(|s| s.as_str()).unwrap_or("")),
        "subscribe" => cli::run_subscribe(&args[1..]),
        "config" => cli::run_config(
            args.get(1).map(|s| s.as_str()).unwrap_or(""),
            args.get(2).map(|s| s.as_str()),
        ),
        "version" | "-V" | "--version" => {
            cli::print_version();
            Ok(())
        }
        "help" | "-h" | "--help" => {
            cli::print_help();
            Ok(())
        }
        other => {
            eprintln!("dwmend: unknown subcommand `{other}`. Try `dwmend help`.");
            std::process::exit(2);
        }
    };
    if subcommand.is_empty()
        && let Err(e) = &result
        && e.downcast_ref::<daemon::AlreadyRunning>().is_none()
    {
        tracing::error!(error = %e, "DWMend failed to start");
    }
    result
}
