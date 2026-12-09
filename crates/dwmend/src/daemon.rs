//! The daemon entry points: `run_daemon` (the real WM event loop) and
//! `run_dryrun` (the read-only diagnostic).
//!
//! Bootstrap order for `run_daemon`:
//!  1. Single-instance check
//!  2. Panic hook
//!  3. PerMonitorV2 DPI awareness
//!  4. AllowSetForegroundWindow (retries 5×)
//!  5. Load config + emit default if missing
//!  6. Spawn WinEvent listener thread
//!  7. Spawn display-change listener thread
//!  8. Build hotkey table, spawn keyboard hook thread
//!  9. Spawn config watcher
//! 10. Build initial WindowManager from EnumWindows
//! 11. Apply initial layout (one retile per workspace), then let the bars
//!     register as app bars
//! 12. Install Ctrl-C → Quit
//! 13. Enter `select!` loop
//! 14. On exit: restore visibility of every managed window + clear snapshot

use crate::commands::{Command, admit, dispatch, resync_after_pause};
use crate::state::{Gaps, WindowManager};
use crate::{
    broadcast, config, events, filter, hotkey, ipc, reaper, recovery, runtime, ui, watcher,
};
use color_eyre::Result;
use color_eyre::eyre::eyre;
use crossbeam_channel::{Receiver, Sender, select, unbounded};
use parking_lot::Mutex;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Diagnostic: print every detected monitor and every window that would (or
/// wouldn't) be managed, with reasons. Touches nothing on the desktop.
pub fn run_dryrun() -> Result<()> {
    dwmend_platform::dpi::set_per_monitor_v2()?;

    let monitors = dwmend_platform::monitor::enumerate()?;
    println!("\n=== MONITORS ({}) ===", monitors.len());
    for (i, m) in monitors.iter().enumerate() {
        let primary = if m.primary { " [PRIMARY]" } else { "" };
        println!(
            "[{i}] {} dpi={}{}\n    bounds    = {:?}\n    work_area = {:?}\n    stable_id = {}",
            m.friendly_name, m.dpi, primary, m.bounds, m.work_area, m.stable_id
        );
    }

    // Use the user's actual config for rule matching.
    let config_path = config::default_path()?;
    let _ = config::ensure_default(&config_path);
    let cfg = config::Config::load(&config_path)?;
    let rules = cfg.compile_rules()?;

    let all = dwmend_platform::enumerate::enumerate_top_level()?;
    let mut managed = 0usize;
    let mut skipped = 0usize;

    println!("\n=== WINDOWS ===");
    for win in &all {
        let title = win.title().unwrap_or_default();
        let class = win.class().unwrap_or_default();
        let exe = win.exe_name();
        let visible = win.is_visible();
        let cloaked_shell = win.is_cloaked_by_shell();
        let owner = win.owner().is_some();
        let alive = win.is_alive();
        let elevated = win.has_higher_integrity_than_self();
        let manage = filter::is_manageable(*win, &rules);

        if !alive || !visible {
            continue; // dead/hidden — not interesting for the report
        }

        let tag = if manage { "MANAGE " } else { "SKIP   " };
        if manage {
            managed += 1;
        } else {
            skipped += 1;
        }
        let fixed_size = manage
            && filter::matching_action(&rules, &exe, &class, &title).is_none()
            && filter::is_fixed_size(win.style().0);
        println!(
            "{tag} hwnd={:#x} class={:?} exe={:?} title={:?} owner={} cloaked_shell={} elevated={}{}",
            win.0,
            class,
            exe,
            title,
            owner,
            cloaked_shell,
            elevated,
            if fixed_size {
                " (floats: can't be resized)"
            } else {
                ""
            }
        );
    }
    println!("\n=== SUMMARY ===\nwould-manage: {managed}\nwould-skip:   {skipped}");

    Ok(())
}

/// Returned by [`run_daemon`] when another DWMend is already running in
/// this session. [`crate::run`] decides what the user sees.
#[derive(Debug)]
pub struct AlreadyRunning {
    /// The running copy answered over the pipe, and so showed a toast.
    pub told_running_copy: bool,
}

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("another dwmend.exe is already running")?;
        if !self.told_running_copy {
            f.write_str(", but it isn't answering. Quit it from the tray, or end it in Task Manager, before starting a new one")?;
        }
        Ok(())
    }
}

impl std::error::Error for AlreadyRunning {}

/// Ask the running DWMend to say so with a toast. It may still be starting,
/// with its pipe not yet open, so keep trying for up to 2 s. Returns whether
/// it answered.
fn tell_running_copy() -> bool {
    let request = serde_json::json!({
        "kind": "cmd",
        "action": "notify info 'DWMend is already running'",
    })
    .to_string();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match dwmend_platform::ipc::client_send(&request) {
            Ok(reply) => {
                tracing::debug!(reply = reply.trim(), "the running DWMend answered");
                return true;
            }
            Err(e) if std::time::Instant::now() >= deadline => {
                tracing::warn!(error = %e, "the running DWMend didn't answer");
                return false;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

pub fn run_daemon() -> Result<()> {
    // Held for the entire daemon lifetime. Dropping the guard at the end
    // of `run_daemon` releases the named mutex so a subsequent launch can
    // start immediately.
    let Some(_instance_guard) = runtime::ensure_single_instance()? else {
        tracing::info!("DWMend is already running; asking it to say so");
        return Err(AlreadyRunning {
            told_running_copy: tell_running_copy(),
        }
        .into());
    };

    runtime::install_panic_hook();
    dwmend_platform::dpi::set_per_monitor_v2()?;
    dwmend_platform::foreground::allow_set_foreground(5)?;

    // ---- config ----------------------------------------------------------
    let config_path = config::default_path()?;
    if config::ensure_default(&config_path)? {
        tracing::info!(path = %config_path.display(), "wrote default config");
    }
    // A broken config must not stop DWMend from starting: run on the
    // built-in defaults and report the problem once toasts are up. Saving a
    // fixed config hot-reloads it.
    let (cfg, mut rules, config_error) = load_startup_config(&config_path);
    // The bar's height is tracked so a config reload can tell when it
    // changes (0 while the bar is off) and resize or toggle the bars.
    let mut bar_height = if cfg.general.bar_enabled {
        cfg.bar.height.max(16)
    } else {
        0
    };
    let gaps = compose_gaps(&cfg);
    let border_color = parse_focus_color(&cfg);
    let bar_colors = parse_bar_colors(&cfg.bar);
    let bar_segments = bar_segments_from_cfg(&cfg.bar);

    // ---- platform listeners ----------------------------------------------
    let winevent_rx = dwmend_platform::winevent::start()?;
    let display_rx = dwmend_platform::display_change::start()?;

    // ---- focus border overlay -------------------------------------------
    if cfg.general.border_width > 0
        && let Err(e) = dwmend_platform::focus_border::start(
            cfg.general.border_width,
            border_color,
            cfg.general.corner_radius,
        )
    {
        tracing::warn!(error = %e, "focus border init failed; continuing without thick border");
    }

    // Hidden window used as a focus target when switching to an empty
    // workspace, so apps we just hid stop receiving keystrokes.
    if let Err(e) = dwmend_platform::focus_sink::start() {
        tracing::warn!(error = %e, "focus sink init failed; empty-workspace focus may linger");
    }

    // ---- hotkey setup ----------------------------------------------------
    // Snapshot what the keybindings are built from now so we can detect
    // changes on reload. Both `router` and `bindings_source` need `mut`
    // because a successful `keyboard::restart` swaps in a new router and the
    // tracked baseline (so subsequent reloads compare against the actual
    // active set, not the startup snapshot).
    let mut bindings_source = keybindings_source(&cfg);
    let (mut router, _) = hotkey::HotkeyRouter::for_config(&cfg);
    let (key_rx, failed_hotkeys) = dwmend_platform::keyboard::start(router.table.clone())?;
    let hotkey_warning = router.registration_failure_message(&failed_hotkeys);

    // ---- command channel & watcher --------------------------------------
    let (cmd_tx, cmd_rx): (Sender<Command>, Receiver<Command>) = unbounded();
    // Publish the sender to the bar so pill clicks can switch workspaces.
    // Done before bar startup so the very first click after the bar is
    // shown is dispatched correctly.
    ui::bar::set_command_tx(cmd_tx.clone());
    ui::peek::set_command_tx(cmd_tx.clone());
    reaper::start(cmd_tx.clone(), Duration::from_secs(5));
    let _watcher = watcher::start(&config_path, cmd_tx.clone())?;
    {
        let tx = cmd_tx.clone();
        ctrlc::set_handler(move || {
            let _ = tx.send(Command::Quit);
        })
        .map_err(|e| eyre!("install Ctrl-C handler: {e}"))?;
    }

    // ---- initial state ---------------------------------------------------
    let monitor_infos = dwmend_platform::monitor::enumerate()?;
    if monitor_infos.is_empty() {
        return Err(eyre!("no monitors detected"));
    }

    // ---- status bars ----------------------------------------------------
    // Start one bar per monitor BEFORE constructing the WindowManager. The
    // bars register as app bars only after the initial scan (see
    // `register_app_bars` below); until then the layout leaves room for
    // them itself (`bar::layout_reserve`).
    if cfg.general.bar_enabled {
        let specs: Vec<ui::bar::BarSpec> = monitor_infos
            .iter()
            .map(|m| ui::bar::BarSpec {
                monitor_id: m.stable_id.clone(),
                bounds: m.bounds,
            })
            .collect();
        if let Err(e) = ui::bar::start(specs, bar_height, bar_colors) {
            tracing::warn!(error = %e, "status bar init failed; continuing without bar");
        } else {
            ui::bar::set_segments(bar_segments);
        }
    }

    // ---- notifications --------------------------------------------------
    // Failure is non-fatal: a missing toast subsystem only loses the
    // pop-up feedback; everything still logs as before.
    let toast_cfg = parse_toast_config(&cfg.notifications);
    let toast_specs = build_toast_specs(&monitor_infos);
    if let Err(e) = ui::toast::start(toast_specs, toast_cfg) {
        tracing::warn!(error = %e, "toast subsystem init failed; logs are the only feedback");
    }
    if let Some(error) = config_error {
        ui::toast::show(
            ui::toast::ToastLevel::Error,
            "Config error, using defaults".to_string(),
        );
        ui::toast::show(ui::toast::ToastLevel::Error, error);
    } else if let Some(summary) = problems_summary(&report_config_problems(&cfg), None) {
        ui::toast::show(ui::toast::ToastLevel::Warn, summary);
    }
    if let Some(warning) = hotkey_warning {
        ui::toast::show(ui::toast::ToastLevel::Warn, warning);
    }

    // ---- window peek (sticky-mode picker) -------------------------------
    // Failure is non-fatal: peek_* actions just become silent no-ops.
    let peek_cfg = parse_peek_config(&cfg.peek, &cfg.general);
    if let Err(e) = ui::peek::start(peek_cfg) {
        tracing::warn!(error = %e, "peek subsystem init failed; peek actions disabled");
    }

    // ---- tray icon ------------------------------------------------------
    // Failure is non-fatal — explorer.exe may not be running yet at boot,
    // or the user may have disabled notification icons entirely. Either
    // way the daemon should keep working without it.
    let tray_rx: Receiver<ui::tray::TrayAction> = match ui::tray::start(ui::tray::TrayConfig {
        config_path: config_path.clone(),
        log_dir: config::data_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
    }) {
        Ok(rx) => rx,
        Err(e) => {
            tracing::warn!(error = %e, "tray init failed; continuing without tray");
            crossbeam_channel::never()
        }
    };

    // ---- IPC server -----------------------------------------------------
    // Listens on `\\.\pipe\DwmendDaemon-v1`. Failure is non-fatal — the
    // daemon still works, scripting from `dwmend cmd` / `dwmend query`
    // just won't be available.
    let ipc_rx_opt = match dwmend_platform::ipc::start() {
        Ok(rx) => Some(rx),
        Err(e) => {
            tracing::warn!(error = %e, "ipc server init failed; cmd/query disabled");
            None
        }
    };

    let mut wm = WindowManager::new(
        monitor_infos,
        cfg.general.workspace_count,
        gaps,
        cfg.general.on_workspace_already_visible.into(),
    )?;
    wm.on_hidden_activation = cfg.general.on_hidden_window_activated.into();
    wm.set_workspace_names(&cfg.general.workspace_names);
    // Apply the configured layout to every workspace before the initial
    // top-level scan so admitted windows split using the right mode from
    // their very first insert.
    wm.apply_layout_mode_all(map_layout(cfg.general.layout));

    // If the previous session didn't shut down cleanly (crash, killed
    // process), the windows it hid on other workspaces are still hidden.
    // Show them before the scan so they're managed again: the snapshot that
    // lists them is overwritten right after.
    let recovered = recovery::unhide_after_unclean_exit();
    if recovered > 0 {
        ui::toast::show(
            ui::toast::ToastLevel::Warn,
            format!("Recovered {recovered} hidden windows"),
        );
    }
    // From here on, a window is in the snapshot before it's hidden.
    wm.snapshot_ahead = true;

    // Initial top-level scan. Every window is admitted before anything is
    // moved, so each one moves once.
    let scan_started = std::time::Instant::now();
    wm.defer_retiles();
    for win in dwmend_platform::enumerate::enumerate_top_level()? {
        if filter::is_manageable(win, &rules) {
            let _ = admit(&mut wm, &rules, win);
        }
    }
    wm.retile_deferred();
    let scan_ms = scan_started.elapsed().as_millis() as u64;
    // Registering the bars as app bars waits on Explorer, which then tells
    // every app the work area changed. Doing it now, in the background,
    // keeps both out of the scan; the layout already left room for the bars,
    // and the work-area change that follows reconciles the monitors.
    ui::bar::register_app_bars();
    recovery::save(&wm)?;
    // Cache of the last id-list we wrote to `hwnds.json`. Used by the
    // periodic save in the select! loop to skip redundant disk writes
    // when the hidden-window set hasn't changed since the previous tick
    // — important when `%LOCALAPPDATA%` is on a network home / OneDrive
    // path where atomic-rename can stall arbitrarily.
    let mut last_saved_ids: Vec<isize> = wm.hidden_window_ids();

    // Background writer that owns the snapshot disk path. The daemon
    // submits id-lists and never blocks on `std::fs::write`/`rename`,
    // so a stalled OneDrive sync or AV scan can no longer freeze the
    // event loop. Failure to spawn is non-fatal: we fall back to a
    // synchronous write inside the loop, matching pre-supervision
    // behaviour, with a warning so the user sees the regression.
    let recovery_writer = match recovery::Writer::start() {
        Ok(w) => Some(w),
        Err(e) => {
            tracing::warn!(error = %e,
                "recovery writer thread failed to spawn; falling back to sync writes");
            None
        }
    };

    let wm = Arc::new(Mutex::new(wm));

    // Push the initial bar state so workspace pills appear at startup.
    wm.lock().publish_bar_state();

    // Spawn the IPC handler thread now that we have the Arc<Mutex<WM>>. It
    // answers queries and subscriptions itself and passes commands to the
    // main loop, which replies once they've run.
    let (ipc_cmd_tx, mut ipc_cmd_rx) = unbounded::<ipc::IpcCommand>();
    if let Some(ipc_rx) = ipc_rx_opt {
        ipc::start(ipc_rx, wm.clone(), ipc_cmd_tx);
    }

    // Single-lock summary. Earlier this had two `wm.lock()` calls inline as
    // macro args, which deadlocked because `parking_lot::Mutex` is NOT
    // re-entrant — both guards lived until the end of the statement, so the
    // second acquire blocked forever on the same thread. The daemon never
    // reached the `select!` loop.
    {
        let guard = wm.lock();
        tracing::info!(
            monitors = guard.monitors.len(),
            windows = guard.windows.len(),
            scan_ms,
            "DWMend running"
        );
    }

    // ---- main select! loop ----------------------------------------------
    let mut last_save = std::time::Instant::now();
    let mut last_alive = std::time::Instant::now();
    let mut event_count: u64 = 0;
    let alive_tick = crossbeam_channel::tick(Duration::from_secs(10));
    // Listener watchdog: every 2 s, poll each platform listener's
    // `is_alive()` flag and respawn dead ones with exponential backoff.
    // Closes the audit's "zombie WM" gap where a panic in any of the
    // three listener threads previously left the daemon running but
    // unresponsive to events / keys / display changes.
    let supervisor_tick = crossbeam_channel::tick(Duration::from_secs(2));
    let mut winevent_health = ListenerHealth::new("winevent");
    let mut keyboard_health = ListenerHealth::new("hotkey");
    let mut display_health = ListenerHealth::new("display");
    // Close / sign-out requests delivered as window messages (see
    // `dwmend_platform::shutdown`).
    let shutdown_rx = dwmend_platform::shutdown::receiver();
    // How far the hotkeys and window layout have caught up with pausing.
    let mut pause_sync = PauseSync::default();
    loop {
        // Bring the bars and the location-change filter in line with
        // whatever this iteration's event or command changed: the border
        // follows the focused window, full-screen windows are watched for
        // leaving full screen, and bars hide behind them.
        {
            let mut wm = wm.lock();
            wm.note_focus();
            wm.note_workspaces();
            ui::bar::set_fullscreen_monitors(wm.fullscreen_monitors());
            dwmend_platform::winevent::watch_location(&wm.watched_windows());
        }
        // A command received this iteration, and the IPC client to answer.
        let mut pending: Option<(Command, Option<ipc::IpcCommand>)> = None;
        select! {
            recv(alive_tick) -> _ => {
                // Heartbeat for log-tailing diagnostics. Demoted to debug
                // because at info it produces ~8,640 lines/day of noise
                // in the rolling file appender.
                tracing::debug!(
                    event_count,
                    seconds = last_alive.elapsed().as_secs(),
                    "select! loop alive"
                );
                last_alive = std::time::Instant::now();
            }
            recv(shutdown_rx) -> reason => {
                tracing::info!(reason = ?reason.ok(), "shutting down at Windows' request");
                break;
            }
            recv(supervisor_tick) -> _ => {
                // Poll each listener's alive flag and attempt restart on
                // dead ones. The keyboard restart needs the current
                // `router.table` (which the config-reload arm may have
                // replaced since startup), so we capture it freshly each
                // tick rather than threading a clone through.
                supervise(
                    &mut winevent_health,
                    dwmend_platform::winevent::is_alive(),
                    dwmend_platform::winevent::restart,
                );
                supervise(
                    &mut keyboard_health,
                    dwmend_platform::keyboard::is_alive(),
                    || {
                        let paused = wm.lock().paused;
                        dwmend_platform::keyboard::restart(router.active_table(paused))?;
                        pause_sync.hotkeys = paused;
                        Ok(())
                    },
                );
                // Retry a pause toggle whose hotkey swap failed.
                if dwmend_platform::keyboard::is_alive() {
                    apply_pause_change(&wm, &router, &rules, &mut pause_sync);
                }
                supervise(
                    &mut display_health,
                    dwmend_platform::display_change::is_alive(),
                    dwmend_platform::display_change::restart,
                );
            }
            recv(winevent_rx) -> ev => {
                let Ok(ev) = ev else { break };
                event_count += 1;
                let mut wm = wm.lock();
                if events::handle(&mut wm, &rules, ev) {
                    wm.publish_bar_state();
                }
            }
            recv(key_rx) -> hk => {
                let Ok(hk) = hk else { break };
                event_count += 1;
                let Some(cmd) = hotkey::peek_key_command(hk.id)
                    .or_else(|| router.command_for(hk.id))
                else {
                    tracing::debug!(?hk, "hotkey id with no mapped command (config reload race?)");
                    continue;
                };
                tracing::debug!(?hk.mods, vk = format!("{:#x}", hk.vk), ?cmd, "hotkey received");
                // While paused, only commands that operate on DWMend itself —
                // TogglePause / Quit / ReloadConfig — are allowed through.
                // Everything else is silently ignored so the user's normal
                // keystrokes pass to the focused app.
                let paused = dwmend_platform::keyboard::PAUSED
                    .load(std::sync::atomic::Ordering::Relaxed);
                if paused && !cmd.allowed_while_paused() {
                    tracing::debug!(?cmd, "ignored while paused");
                    continue;
                }
                match &cmd {
                    Command::Quit => {
                        let _ = cmd_tx.send(Command::Quit);
                    }
                    Command::ReloadConfig => {
                        let _ = cmd_tx.send(Command::ReloadConfig);
                    }
                    _ => {
                        let mut wm = wm.lock();
                        if let Err(e) = dispatch(&mut wm, cmd) {
                            tracing::warn!(error = %e, "command failed");
                        }
                        wm.publish_bar_state();
                    }
                }
                apply_pause_change(&wm, &router, &rules, &mut pause_sync);
            }
            recv(display_rx) -> _ => {
                event_count += 1;
                tracing::info!("display topology changed; reconciling");
                let infos = match dwmend_platform::monitor::enumerate() {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!(error = %e, "monitor enumerate failed");
                        continue;
                    }
                };
                // Resync the toast subsystem to the new topology BEFORE
                // the WM lock is taken so toasts emitted during the
                // reconcile can target the correct monitor list.
                ui::toast::sync_monitors(build_toast_specs(&infos));
                let mut wm = wm.lock();
                if let Err(e) = wm.reconcile_monitors(infos) {
                    tracing::warn!(error = %e, "reconcile_monitors failed");
                }
                wm.publish_bar_state();
            }
            recv(tray_rx) -> ev => {
                let Ok(action) = ev else { break };
                event_count += 1;
                // Tray actions translate 1:1 to the equivalent daemon
                // command; we route through cmd_tx so the existing
                // Quit / ReloadConfig handlers in the cmd_rx arm pick
                // them up unchanged.
                let cmd = match action {
                    ui::tray::TrayAction::TogglePause => Command::TogglePause,
                    ui::tray::TrayAction::ReloadConfig => Command::ReloadConfig,
                    ui::tray::TrayAction::Quit => Command::Quit,
                };
                tracing::info!(?action, "tray action received");
                let _ = cmd_tx.send(cmd);
            }
            recv(cmd_rx) -> cmd => {
                let Ok(cmd) = cmd else { break };
                pending = Some((cmd, None));
            }
            recv(ipc_cmd_rx) -> req => {
                match req {
                    Ok(req) => pending = Some((req.cmd.clone(), Some(req))),
                    // The IPC handler is gone. A closed channel is always
                    // ready, so stop selecting on it.
                    Err(_) => ipc_cmd_rx = crossbeam_channel::never(),
                }
            }
        }

        // Commands from the two channels above. IPC clients are told the
        // outcome once the command has run.
        if let Some((cmd, ipc_req)) = pending {
            event_count += 1;
            if let Command::Quit = cmd {
                tracing::info!("Quit received; shutting down");
                if let Some(req) = ipc_req {
                    req.finish(Ok(Vec::new()));
                }
                break;
            }
            let outcome: std::result::Result<Vec<String>, String> = match cmd {
                Command::ReloadConfig | Command::ConfigChanged => {
                    match config::Config::load(&config_path) {
                        Ok(new_cfg) => match new_cfg.compile_rules() {
                            Ok(new_rules) => {
                                let mut warnings = Vec::new();
                                // Hot-reload `[keybindings]` by tearing
                                // down the listener and respawning it
                                // with a fresh hotkey table. The
                                // EVENT_TX channel survives the
                                // restart, so `key_rx` keeps working.
                                if keybindings_source(&new_cfg) != bindings_source {
                                    let (new_router, _) =
                                        hotkey::HotkeyRouter::for_config(&new_cfg);
                                    let paused = wm.lock().paused;
                                    match dwmend_platform::keyboard::restart(
                                        new_router.active_table(paused),
                                    ) {
                                        Ok(failed) => {
                                            pause_sync.hotkeys = paused;
                                            let n = new_router.id_to_command.len();
                                            let warning =
                                                new_router.registration_failure_message(&failed);
                                            router = new_router;
                                            bindings_source = keybindings_source(&new_cfg);
                                            tracing::info!(count = n, "keybindings hot-reloaded");
                                            ui::toast::show(
                                                ui::toast::ToastLevel::Info,
                                                format!("Bindings reloaded ({n})"),
                                            );
                                            if let Some(warning) = warning {
                                                ui::toast::show(
                                                    ui::toast::ToastLevel::Warn,
                                                    warning,
                                                );
                                            }
                                        }
                                        Err(e) => {
                                            tracing::error!(error = %e,
                                                    "keybinding hot-reload failed; \
                                                     old bindings still active");
                                            ui::toast::show(
                                                ui::toast::ToastLevel::Error,
                                                "Keybinding reload failed".to_string(),
                                            );
                                            warnings.push(format!(
                                                "keybinding reload failed, so the old \
                                                     bindings are still active: {e}"
                                            ));
                                        }
                                    }
                                }
                                // Bar height is hot-reloadable: resize or
                                // toggle the bars. The shell then changes
                                // the work area, which arrives as a display
                                // change and reconciles the monitors, so
                                // tiles and toasts move with the bar.
                                let new_bar_h = if new_cfg.general.bar_enabled {
                                    new_cfg.bar.height.max(16)
                                } else {
                                    0
                                };
                                if new_bar_h != bar_height {
                                    let infos = match dwmend_platform::monitor::enumerate() {
                                        Ok(v) => v,
                                        Err(e) => {
                                            tracing::warn!(error = %e,
                                                    "monitor enumerate failed during \
                                                     bar-height reload");
                                            Vec::new()
                                        }
                                    };
                                    // Turning the bar off hides it (rather
                                    // than shrinking it); turning it on
                                    // starts it if it was off at launch.
                                    let applied = apply_bar_height(new_bar_h, &infos, &new_cfg.bar);
                                    if !infos.is_empty() {
                                        ui::toast::sync_monitors(build_toast_specs(&infos));
                                    }
                                    tracing::info!(
                                        old = bar_height,
                                        new = applied,
                                        "bar height hot-reloaded"
                                    );
                                    bar_height = applied;
                                }
                                rules = new_rules;
                                let mut wm = wm.lock();
                                wm.gaps = compose_gaps(&new_cfg);
                                // Re-apply the configured layout mode
                                // to every workspace. Runtime
                                // `toggle_layout` overrides are
                                // intentionally lost on reload — the
                                // config file is the source of truth
                                // for the desired baseline.
                                wm.apply_layout_mode_all(map_layout(new_cfg.general.layout));
                                dwmend_platform::focus_border::set_color(parse_focus_color(
                                    &new_cfg,
                                ));
                                dwmend_platform::focus_border::set_width(
                                    new_cfg.general.border_width,
                                );
                                dwmend_platform::focus_border::set_radius(
                                    new_cfg.general.corner_radius,
                                );
                                // Bar theme + segments are hot-reloadable.
                                ui::bar::set_colors(parse_bar_colors(&new_cfg.bar));
                                ui::bar::set_segments(bar_segments_from_cfg(&new_cfg.bar));
                                // Toast subsystem: colours, TTL,
                                // concurrency cap, and the
                                // master `enabled` switch flow
                                // straight through. In-flight
                                // toasts complete with the
                                // values they were spawned under.
                                ui::toast::set_config(parse_toast_config(&new_cfg.notifications));
                                // Peek picker config is hot-reloadable. An
                                // already-open session keeps the values it
                                // was opened with so colours don't change
                                // mid-pick (matches the toast pattern).
                                ui::peek::set_config(parse_peek_config(
                                    &new_cfg.peek,
                                    &new_cfg.general,
                                ));
                                wm.on_already_visible =
                                    new_cfg.general.on_workspace_already_visible.into();
                                wm.on_hidden_activation =
                                    new_cfg.general.on_hidden_window_activated.into();
                                wm.set_workspace_names(&new_cfg.general.workspace_names);
                                let _ = wm.retile_all();
                                wm.publish_bar_state();
                                tracing::info!("config reloaded");
                                let problems = report_config_problems(&new_cfg);
                                match problems_summary(&problems, Some("Config reloaded")) {
                                    Some(summary) => {
                                        ui::toast::show(ui::toast::ToastLevel::Warn, summary)
                                    }
                                    None => ui::toast::show(
                                        ui::toast::ToastLevel::Info,
                                        "Config reloaded".to_string(),
                                    ),
                                }
                                warnings.extend(problems);
                                broadcast::emit(broadcast::Event::ConfigReloaded {
                                    warnings: warnings.clone(),
                                });
                                Ok(warnings)
                            }
                            Err(e) => {
                                tracing::error!(error = %e, "bad rules; keeping old");
                                ui::toast::show(
                                    ui::toast::ToastLevel::Error,
                                    format!("Config rejected: {e}"),
                                );
                                Err(format!("config rejected: {e}"))
                            }
                        },
                        Err(e) => {
                            tracing::error!(error = %e, "config reload failed");
                            ui::toast::show(
                                ui::toast::ToastLevel::Error,
                                format!("Config reload failed: {e}"),
                            );
                            Err(format!("config reload failed: {e}"))
                        }
                    }
                }
                Command::Reap => {
                    let mut wm = wm.lock();
                    // Resuming drops dead windows anyway; reaping now
                    // would retile windows the user is arranging by hand.
                    if !wm.paused {
                        let dead: Vec<_> = wm
                            .windows
                            .keys()
                            .copied()
                            .filter(|id| !dwmend_platform::window::Window(id.0).is_alive())
                            .collect();
                        for id in dead {
                            let _ = wm.unmanage(id);
                        }
                        wm.publish_bar_state();
                    }
                    Ok(Vec::new())
                }
                other => {
                    let result = {
                        let mut wm = wm.lock();
                        // Bar clicks and `dwmend cmd` respect pause like
                        // hotkeys do.
                        if wm.paused && !other.allowed_while_paused() {
                            tracing::debug!(cmd = ?other, "ignored while paused");
                            Err("DWMend is paused".to_string())
                        } else {
                            let result = dispatch(&mut wm, other).map_err(|e| {
                                tracing::warn!(error = %e, "command failed");
                                e.to_string()
                            });
                            wm.publish_bar_state();
                            result.map(|()| Vec::new())
                        }
                    };
                    apply_pause_change(&wm, &router, &rules, &mut pause_sync);
                    result
                }
            };
            if let Some(req) = ipc_req {
                req.finish(outcome);
            }
        }

        if last_save.elapsed() > Duration::from_secs(1) {
            // Snapshot the hidden-window list under a SHORT critical section
            // so the (potentially slow) disk write does not block events /
            // hotkeys. The atomic-rename in `save_ids` can stall arbitrarily
            // on OneDrive sync, antivirus scan, or a network home directory.
            //
            // The list only changes when a workspace switch or stack cycle
            // hides or shows windows, so most ticks skip the write entirely;
            // checking every second keeps a crash right after a switch from
            // losing track of the windows it just hid.
            let (generation, ids) = {
                let wm = wm.lock();
                (recovery::next_generation(), wm.hidden_window_ids())
            };
            if ids != last_saved_ids {
                // Hand off to the dedicated writer thread so the disk
                // path is fully off the event loop. The fallback (sync
                // write) is only reached if Writer::start failed at
                // boot — in that case we accept the legacy stall risk
                // rather than losing the snapshot entirely.
                let queued = match recovery_writer.as_ref() {
                    Some(w) => w.submit(generation, ids.clone()),
                    None => recovery::save_at(generation, &ids).is_ok(),
                };
                if queued {
                    wm.lock().snapshot_queued(ids.clone());
                    last_saved_ids = ids;
                }
            }
            last_save = std::time::Instant::now();
        }
    }

    // ---- shutdown --------------------------------------------------------
    tracing::info!("restoring visibility of all managed windows");
    broadcast::close_all();
    let still_hidden = {
        let mut wm = wm.lock();
        wm.restore_all_managed_windows();
        wm.hidden_window_ids()
    };
    dwmend_platform::focus_border::stop();
    dwmend_platform::focus_sink::stop();
    ui::bar::stop();
    ui::toast::stop();
    ui::peek::stop();
    ui::tray::stop();
    dwmend_platform::keyboard::stop();
    dwmend_platform::winevent::stop();
    // Drain any in-flight snapshot write before we delete the file
    // below — otherwise the worker could race `clear()` and recreate
    // hwnds.json after we've removed it, leaving a stale snapshot for
    // the next startup to interpret as crash-recovery state.
    if let Some(mut w) = recovery_writer {
        w.shutdown();
    }
    if still_hidden.is_empty() {
        let _ = recovery::clear();
    } else {
        // Windows refused to show some windows. Leave them in the snapshot,
        // so the next start (or `dwmend restore`) shows them.
        tracing::warn!(
            count = still_hidden.len(),
            "some windows couldn't be shown; keeping them in the recovery snapshot"
        );
        if let Err(e) = recovery::save_ahead(&still_hidden) {
            tracing::warn!(error = %e, "recovery snapshot write failed");
        }
    }
    dwmend_platform::shutdown::cleanup_finished();
    tracing::info!("DWMend exited cleanly");
    Ok(())
}

// ---- helpers ---------------------------------------------------------------

/// Log each of the config's non-fatal problems, and return them.
fn report_config_problems(cfg: &config::Config) -> Vec<String> {
    let problems = cfg.problems();
    for problem in &problems {
        tracing::warn!(%problem, "config problem");
    }
    problems
}

/// One line for a toast: `2 config problems: a; b`, or with a `lead`,
/// `Config reloaded with 1 problem: a`. `None` if there are none.
fn problems_summary(problems: &[String], lead: Option<&str>) -> Option<String> {
    if problems.is_empty() {
        return None;
    }
    let n = problems.len();
    let noun = if n == 1 { "problem" } else { "problems" };
    let lead = match lead {
        Some(lead) => format!("{lead} with {n} {noun}"),
        None => format!("{n} config {noun}"),
    };
    Some(format!("{lead}: {}", problems.join("; ")))
}

/// What the hotkey table is built from: `[general] mod` and the user's
/// `[keybindings]`. The hotkeys are re-registered when this changes.
fn keybindings_source(cfg: &config::Config) -> (String, std::collections::HashMap<String, String>) {
    (cfg.general.modifier.clone(), cfg.keybindings.clone())
}

/// Load the user's config, falling back to the built-in default when it
/// doesn't parse or its rules don't compile. The returned one-line error is
/// shown as a toast once the toast subsystem is up.
fn load_startup_config(path: &Path) -> (config::Config, Vec<config::Rule>, Option<String>) {
    let loaded = config::Config::load(path).and_then(|cfg| {
        let rules = cfg.compile_rules()?;
        Ok((cfg, rules))
    });
    match loaded {
        Ok((cfg, rules)) => (cfg, rules, None),
        Err(e) => {
            tracing::error!(path = %path.display(), error = %e,
                "config is invalid; running on the built-in defaults until it is fixed");
            let summary = e.to_string().lines().next().unwrap_or_default().to_string();
            let cfg = config::Config::builtin_default();
            let rules = cfg.compile_rules().unwrap_or_default();
            (cfg, rules, Some(summary))
        }
    }
}

/// How far the daemon has caught up with the current pause state. The two
/// parts are tracked separately because re-registering hotkeys can fail and
/// is then retried, while the window resync must run once per resume.
#[derive(Default)]
struct PauseSync {
    /// Pause state the window layout was last brought in line with.
    layout: bool,
    /// Pause state the registered hotkeys reflect. While paused only pause /
    /// reload / quit stay registered.
    hotkeys: bool,
}

/// Bring the registered hotkeys and window state in line with a pause
/// toggle. Pausing releases every binding except pause / reload / quit, so
/// apps get their shortcuts back; resuming re-registers them all and
/// catches up on windows opened, closed or moved while paused. A failed
/// hotkey swap is retried on the next call.
fn apply_pause_change(
    wm: &Mutex<WindowManager>,
    router: &hotkey::HotkeyRouter,
    rules: &[config::Rule],
    sync: &mut PauseSync,
) {
    let paused = wm.lock().paused;
    if paused != sync.hotkeys {
        // Failures were already reported when these bindings were loaded.
        match dwmend_platform::keyboard::restart(router.active_table(paused)) {
            Ok(_) => sync.hotkeys = paused,
            Err(e) => tracing::error!(error = %e, paused,
                "re-registering hotkeys for the pause state failed; will retry"),
        }
    }
    if paused != sync.layout {
        sync.layout = paused;
        if !paused {
            let mut wm = wm.lock();
            resync_after_pause(&mut wm, rules);
            wm.publish_bar_state();
        }
    }
}

/// Apply a new bar reservation from a config reload: `0` hides the bars,
/// anything else shows them at that height, starting the bar thread if the
/// bar was disabled at launch. Returns the height actually reserved.
fn apply_bar_height(
    height: i32,
    monitors: &[dwmend_platform::monitor::MonitorInfo],
    bar_cfg: &config::Bar,
) -> i32 {
    if height == 0 {
        ui::bar::set_visible(false);
        return 0;
    }
    ui::bar::set_visible(true);
    if ui::bar::is_running() {
        ui::bar::set_height(height);
        return height;
    }
    let specs = monitors
        .iter()
        .map(|m| ui::bar::BarSpec {
            monitor_id: m.stable_id.clone(),
            bounds: m.bounds,
        })
        .collect();
    match ui::bar::start(specs, height, parse_bar_colors(bar_cfg)) {
        Ok(()) => {
            ui::bar::set_segments(bar_segments_from_cfg(bar_cfg));
            height
        }
        Err(e) => {
            tracing::warn!(error = %e, "status bar init failed; continuing without bar");
            0
        }
    }
}

/// Build a `Gaps` from the config. The bar needs no room here: the shell
/// keeps it out of the work area (see `ui::appbar`), and
/// `bar::layout_reserve` covers the case where it couldn't.
fn compose_gaps(cfg: &config::Config) -> Gaps {
    Gaps {
        inner: cfg.general.gap,
        top: cfg.general.outer_gap_top,
        right: cfg.general.outer_gap_right,
        bottom: cfg.general.outer_gap_bottom,
        left: cfg.general.outer_gap_left,
    }
}

/// Resolve the focused-overlay colour from config. Bad colour strings log a
/// warning and fall back to a bright sky-blue so a typo never blocks startup.
fn parse_focus_color(cfg: &config::Config) -> u32 {
    const FALLBACK: u32 = dwmend_platform::dwm::rgb(0x4F, 0xC3, 0xF7);
    config::parse_border_color(&cfg.general.focused_border_color).unwrap_or_else(|e| {
        tracing::warn!(
            value = %cfg.general.focused_border_color,
            error = %e,
            "bad focused_border_color; using default sky-blue"
        );
        FALLBACK
    })
}

/// Build a `BarColors` from the `[bar.colors]` config table. Each field is
/// parsed independently so a single typo only fails its own slot — the
/// rest of the bar still reflects the user's edits.
fn parse_bar_colors(cfg: &config::Bar) -> ui::bar::BarColors {
    let defaults = ui::bar::BarColors::default();
    let parse = |name: &str, s: &str, fallback: u32| {
        config::parse_border_color(s).unwrap_or_else(|e| {
            tracing::warn!(field = name, value = s, error = %e,
                "bad bar color; using default");
            fallback
        })
    };
    ui::bar::BarColors {
        background: parse("background", &cfg.colors.background, defaults.background),
        foreground: parse("foreground", &cfg.colors.foreground, defaults.foreground),
        active_bg: parse("active_bg", &cfg.colors.active_bg, defaults.active_bg),
        active_fg: parse("active_fg", &cfg.colors.active_fg, defaults.active_fg),
        visible_outline: parse(
            "visible_outline",
            &cfg.colors.visible_outline,
            defaults.visible_outline,
        ),
        dim_fg: parse("dim_fg", &cfg.colors.dim_fg, defaults.dim_fg),
    }
}

/// Translate `[bar]` segment toggles into the bar crate's `BarSegments`.
fn bar_segments_from_cfg(cfg: &config::Bar) -> ui::bar::BarSegments {
    ui::bar::BarSegments {
        icon: cfg.show_icon,
        workspaces: cfg.show_workspaces,
        focused_title: cfg.show_focused_title,
        clock: cfg.show_clock,
        battery: cfg.show_battery,
        network: cfg.show_network,
        pause_indicator: cfg.show_pause_indicator,
        layout: cfg.show_layout,
    }
}

/// TOML `general.layout` → layout-engine enum. Kept in `daemon.rs` so
/// `dwmend-layout` doesn't need to know about serde / the wire format.
fn map_layout(k: config::LayoutKind) -> dwmend_layout::bsp::LayoutMode {
    match k {
        config::LayoutKind::Dwindle => dwmend_layout::bsp::LayoutMode::Dwindle,
        config::LayoutKind::Spiral => dwmend_layout::bsp::LayoutMode::Spiral,
    }
}
/// Build a `PeekConfig` from the `[peek]` section. The `highlight`
/// field falls back to `general.focused_border_color` when blank,
/// so peek matches the focus overlay by default — if the user has
/// already themed one, the other follows automatically.
fn parse_peek_config(peek: &config::Peek, general: &config::General) -> ui::peek::PeekConfig {
    let defaults = ui::peek::PeekConfig::default();
    let parse = |name: &str, s: &str, fallback: u32| {
        if s.is_empty() {
            return fallback;
        }
        config::parse_border_color(s).unwrap_or_else(|e| {
            tracing::warn!(field = name, value = s, error = %e,
                "bad peek color; using default");
            fallback
        })
    };
    let focus_color =
        config::parse_border_color(&general.focused_border_color).unwrap_or(defaults.highlight);
    ui::peek::PeekConfig {
        enabled: peek.enabled,
        width_ratio: peek.width_ratio.clamp(0.3, 1.0),
        cell_aspect: peek.cell_aspect.max(0.5),
        cell_min_w: peek.cell_min_w.max(64),
        cell_max_w: peek.cell_max_w.max(peek.cell_min_w + 1),
        show_titles: peek.show_titles,
        background: parse("background", &peek.background, defaults.background),
        foreground: parse("foreground", &peek.foreground, defaults.foreground),
        // Empty string in the highlight field => follow the focus
        // overlay colour. Otherwise honour the user's explicit value.
        highlight: if peek.highlight.is_empty() {
            focus_color
        } else {
            parse("highlight", &peek.highlight, focus_color)
        },
    }
}
/// Build a `ToastConfig` from the `[notifications]` config table.
/// Bad colour strings fall back to the toast subsystem's defaults
/// with a per-field warning so a typo never blocks startup.
fn parse_toast_config(cfg: &config::Notifications) -> ui::toast::ToastConfig {
    let defaults = ui::toast::ToastColors::default();
    let parse = |name: &str, s: &str, fallback: u32| {
        config::parse_border_color(s).unwrap_or_else(|e| {
            tracing::warn!(field = name, value = s, error = %e,
                "bad notifications color; using default");
            fallback
        })
    };
    ui::toast::ToastConfig {
        enabled: cfg.enabled,
        ttl_ms: cfg.ttl_ms,
        max_concurrent: cfg.max_concurrent.max(1),
        anchor: match cfg.anchor {
            config::NotificationAnchor::TopRight => ui::toast::ToastAnchor::TopRight,
        },
        colors: ui::toast::ToastColors {
            info_bg: parse("info_bg", &cfg.colors.info_bg, defaults.info_bg),
            info_fg: parse("info_fg", &cfg.colors.info_fg, defaults.info_fg),
            warn_bg: parse("warn_bg", &cfg.colors.warn_bg, defaults.warn_bg),
            warn_fg: parse("warn_fg", &cfg.colors.warn_fg, defaults.warn_fg),
            error_bg: parse("error_bg", &cfg.colors.error_bg, defaults.error_bg),
            error_fg: parse("error_fg", &cfg.colors.error_fg, defaults.error_fg),
        },
    }
}

/// Build per-monitor `ToastSpec`s from a fresh `MonitorInfo` list. Toasts
/// sit inside the work area, which the shell already shrinks for the bar;
/// only a bar that couldn't register as an app bar is subtracted here, so
/// toasts and the clock zone never overlap.
fn build_toast_specs(infos: &[dwmend_platform::monitor::MonitorInfo]) -> Vec<ui::toast::ToastSpec> {
    infos
        .iter()
        .map(|m| {
            let mut wa = m.work_area;
            let reserve = ui::bar::layout_reserve(&m.stable_id, m.dpi);
            if reserve > 0 && wa.h > reserve {
                wa.y += reserve;
                wa.h -= reserve;
            }
            ui::toast::ToastSpec {
                monitor_id: m.stable_id.clone(),
                work_area: wa,
                dpi: m.dpi,
            }
        })
        .collect()
}

/// Per-listener watchdog state used by the supervisor tick.
///
/// A "listener" here is any background thread the daemon depends on for
/// input (winevent, keyboard, display_change). When the platform-level
/// `is_alive()` flips to false the supervisor calls `restart()` with
/// exponential backoff and surfaces a one-shot toast on persistent
/// failure. Without this, a panic or init failure inside a listener
/// thread would leave the daemon "alive but blind" — the audit's
/// most-cited Tier-1 risk.
struct ListenerHealth {
    name: &'static str,
    failures: u32,
    last_attempt: std::time::Instant,
    was_alive: bool,
    toasted: bool,
}

impl ListenerHealth {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            failures: 0,
            // Set well in the past so the first restart attempt fires
            // immediately on first detection rather than waiting for the
            // initial backoff window to elapse.
            last_attempt: std::time::Instant::now() - std::time::Duration::from_secs(60),
            was_alive: true,
            toasted: false,
        }
    }

    /// Backoff before the next restart attempt: 1, 2, 4, 8, 16, 30 s (cap).
    fn backoff(&self) -> std::time::Duration {
        let secs = match self.failures {
            0..=5 => 1u64 << self.failures,
            _ => 30,
        };
        std::time::Duration::from_secs(secs.min(30))
    }
}

/// Run one supervisor tick for a single listener. Either declares recovery
/// (and resets the counter), or attempts restart with backoff. The
/// `try_restart` closure is the listener-specific spawn entry point
/// (e.g. `dwmend_platform::winevent::restart`), kept as a closure so the
/// keyboard variant can capture the current `HotkeyTable`.
fn supervise<F: FnMut() -> Result<()>>(
    health: &mut ListenerHealth,
    is_alive: bool,
    mut try_restart: F,
) {
    if is_alive {
        if !health.was_alive || health.failures > 0 {
            tracing::info!(
                listener = health.name,
                attempts = health.failures,
                "listener recovered"
            );
            ui::toast::show(
                ui::toast::ToastLevel::Info,
                format!("{} listener recovered", health.name),
            );
            health.failures = 0;
            health.toasted = false;
        }
        health.was_alive = true;
        return;
    }

    let now = std::time::Instant::now();
    if health.was_alive {
        // First tick after death: log the transition before any retry.
        tracing::error!(listener = health.name, "listener thread died");
        health.was_alive = false;
    }

    if now.duration_since(health.last_attempt) < health.backoff() {
        return;
    }

    health.last_attempt = now;
    health.failures += 1;
    match try_restart() {
        Ok(()) => tracing::info!(
            listener = health.name,
            attempt = health.failures,
            "attempting listener restart"
        ),
        Err(e) => tracing::error!(
            listener = health.name,
            attempt = health.failures,
            error = %e,
            "listener restart failed"
        ),
    }

    // One-shot toast on persistent failure. Three failures at the
    // 1/2/4-second cadence is ~7 s of dead listener — long enough that
    // the user has noticed, short enough to be actionable.
    if health.failures == 3 && !health.toasted {
        health.toasted = true;
        ui::toast::show(
            ui::toast::ToastLevel::Error,
            format!("{} listener cannot recover", health.name),
        );
    }
}
