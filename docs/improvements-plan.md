# DWMend improvements plan

Handoff from the review and bug-fix session of 2026-12-03, for continuing in a fresh session. It stands on its own: read sections 1 to 3, settle the decisions in section 3, then work through the batches in section 6.

## 1. Where things stand

**Code state:** the bug-fix work (39 files) is committed as `f3b6e26` on `main`, on top of `505ae4e`. Each improvement since then lands as its own commit; batch 5 ends at `132dd73`, plus its docs commit, and batch 6 (packaging) at `25e2a4d`, plus its docs commit; batch 7 is under way (`4f3abd2` so far); batch 8 (review fixes and #27, the Windows theme) is done.

That commit fixes the ten bugs from the review and the problems found while fixing them:

| Area | What changed |
|---|---|
| Executables | `dwmend.exe` no longer opens a console window. A new console twin, `dwmendc.exe`, is for terminals and scripts. Installer and sign-out close requests shut DWMend down cleanly. |
| Crash recovery | Starting DWMend shows the windows a crashed session left hidden. Snapshot entries record each window's process id and start time, so a reused window handle is never acted on. |
| Hidden windows | When an app brings forward a window on a hidden workspace, DWMend switches to that workspace. `on_hidden_window_activated = "move_here"` moves the window instead. |
| Floating windows | Floats stay where you drag them, and monocle no longer stretches them. The focus border hides during a mouse drag or resize and is redrawn where the window is dropped. |
| Pause | Pausing releases every hotkey except pause, reload and quit, and blocks other commands. Resuming catches up on window changes. Restarting the hotkey listener never worked before, so neither did keybinding hot reload. |
| Startup windows | Windows that were minimised when DWMend started are tiled once they're restored or focused. |
| Config | A broken config at startup falls back to the built-in defaults and shows a one-line error. The file watcher reloads once a save has finished. `bar_enabled` hot-reloads. |
| Rules | `float` applies as the window appears. A new `manage` action tiles windows DWMend normally skips. Title rules are re-checked for 3 s after a window appears. A late `ignore` match shows the window again if DWMend had hidden it. |
| Elevated apps | Exe names now resolve. Windows of higher-integrity (administrator) processes are left alone. |
| Show/hide tracking | Bursts of shows and hides from rapid workspace switching are matched to DWMend's own operations in order, instead of being mistaken for the app's. |

**Verified:**
- **Build checks:**
  - `cargo fmt`.
  - `cargo clippy --workspace --all-targets -- -D warnings`, clean apart from 5 pre-existing manifest warnings (see Q3).
  - `cargo test --workspace --all-targets`: 100 + 39 + 1 tests.
- **Live on the dev machine:**
  - Startup.
  - Pause swapping the hotkeys from 43 to 2 and back.
  - A half-written config save causing exactly one reload.
  - Keybinding hot reload.
  - Bar on/off.
  - Rapid workspace switching.
  - Hidden-window activation.
  - Floating-window drag.
  - Crash recovery after a hard kill.
  - A broken config at startup.
  - Autostart enable/disable.
  - A clean quit.

**Batch 1 (quick wins), 2026-12-04:** Q1–Q12 and notify 9, one commit each from `08c2c37` to `c664569`. Each was checked with fmt, clippy and tests, now 107 + 39 + 1. The final tree also passes `cargo +1.91 check --locked` and `cargo deny check`. Live checks on the release build:
- Startup: `registered=43 failed=1`, and the Q11 toast naming Alt+Shift+R.
- `dwmendc --version`, `config check` and `query ping` over the pipe (Q6, Q7).
- `send_to_workspace 3` on a Notepad window: it moved to hidden workspace 3, and focus went back to VS Code on workspace 1 (Q8).
- A half-written save (truncate, then write 50 ms later) caused exactly one `config reloaded` under notify 9.
- A keybinding edit hot-reloaded (`registered=44 failed=1`) and showed both "Bindings reloaded" and the Q11 warning.
- The tray's "Open Config File" opened VS Code, which is registered for `.toml` through `OpenWithProgids`. So the Notepad fallback (Q9) is still unexercised.
- Killing Explorer logged `tray icon re-added after the taskbar was recreated` (Q10).
- The first run renamed yesterday's `dwmend.log.2026-12-03` to `dwmend.2026-12-03.log` (Q5).
- A clean quit re-showed the window on workspace 3.

**Batch 2 (configuration and feedback), 2026-12-04, on machine B:** #16, #17 and #18, one commit each (`1e14288`, `f69c19b`, `4b818ab`). Each was checked with fmt, clippy and tests, now 126 + 39 + 1. The final tree passes `cargo +1.91 check --locked` and `cargo deny check`. #18 had a code review, which found that a server-ended stream lost buffered events and errored on the client; that was fixed before the commit. A scratch test (not committed) also ran the new pipe server with a stream open alongside 20 concurrent requests. Live checks on the release build, with 2 monitors:
- **Startup:** `registered=44 failed=0`, no config problems. This machine's old-style full keybinding table behaves as before.
- **#18 `cmd`:**
  - `workspace 42` and an unknown action replied `ok:false` with the reason, and exited 1.
  - While paused, `workspace 3` was refused with "DWMend is paused", while `notify` still ran.
  - `quit` replied `{"ok":true}` before shutting down.
- **#18 `subscribe`:** `dwmendc subscribe` received every event type except `monitors_changed`, which needs a display change: workspace swaps across the two monitors, `focus_changed` (including the user's own clicks), Notepad's `window_managed`, a `title_changed`, `window_moved` from `send_to_workspace` and `move_to_workspace`, `pause_changed` both ways, and `config_reloaded` with warnings. It exited 0 when DWMend quit.
- **#17:**
  - A typo'd key logged `config problem` and `reload_config` replied with `warnings`.
  - A save with 5 problems (unknown keys and a bad binding) logged all 5. The user confirmed the warning toast wrapped onto 3 lines and ended in "…". The bad `ALT+W` override kept the default, so 44 bindings stayed.
- **#16:**
  - `mod = "SUPER+ALT"` plus `"$mod+W" = "none"` over the old literal ALT table resolved to 87 bindings (44 ALT and 43 SUPER+ALT). Windows reserves 15 of the Win+Alt combos, so it logged `registered=72 failed=15`.
  - With `mod` back to ALT, `"$mod+W" = "none"` next to the table's `"ALT+W" = "close"` was reported as a duplicate by the log, the toast and `config check` (exit 1). `$mod+W` won, giving `registered=43`.
  - Restoring the config gave `registered=44` again.
- **Multi-monitor** (first time):
  - Swapping a workspace shown on the other monitor works.
  - `focus_monitor` left and right work, and is a no-op where there's no monitor in that direction.
  - A workspace shown on the offset 1920×1200 monitor tiles inside its work area, minus the bar and gaps.
  - `move_to_workspace` across monitors moves the window and focus follows it.
  - The user confirmed both bars' pills were correct.
  - Found: `focus_monitor` onto an empty workspace leaves focus behind (see #20).
- **Clean quit:** `DWMend exited cleanly`, and the snapshot was removed.
- **Unexplained reload:** one extra `config reloaded` was logged at 03:35:31Z with no save by the agent. The content was unchanged, and something else probably touched the file (VS Code had the folder open). It's harmless, but worth watching for in later live checks.

**Batch 3 (look and feel), 2026-12-04, on machine B:** N1, #13, #12, #14, #15 and #11, plus the #20 "focus left behind on an empty monitor" fix, one commit each (`730f5d9`, `692a5fb`, `83620e7`, `01c25f9`, `3641371`, `266ada8`, `f10ce3c`). Each was checked with fmt, clippy and tests, now 135 + 41 + 13. The final tree passes `cargo +1.91 check --locked` and `cargo deny check` (3 duplicate-crate warnings only, as before). #15 had a code review, which found two fallback bugs (a redundant TaskbarCreated, and hot-plug without Explorer); both were fixed before the commit. Each design was agreed before coding (see the "As built" notes in section 5). Live checks on the release build, measured with DWM frame bounds and `dwmendc subscribe` where possible:
- **#15:**
  - Both work areas start below the bars (y 28; 247 + 28 = 275).
  - A maximised, rule-ignored Notepad stopped at the bar; the user confirmed its title bar was fully visible.
  - A hard kill released both reserved strips at once (work areas back to the monitor tops at 0 s), and a clean quit did too.
  - A clean quit now logs `status bar thread exited` before `DWMend exited cleanly`.
- **#12:** every visible gap measured exactly 8 px (between tiles, at the screen edges and below the bar) on both monitors, including Revu, which has no invisible border.
- **N1:**
  - A programmatic maximise put the frame exactly on the work area, with the ring pulled inside it; on restore the ring followed back.
  - A `SetWindowPos` from outside the app (an "app resizing itself") was followed.
  - The user confirmed the ring follows a live float drag and resize, and hugs the window after Win+Arrow.
- **#13:**
  - File Explorer's F11 (on each monitor) and Vivaldi's F11 each gave a `full-screen state changed … App` / `… No` pair and `fullscreen_changed` events.
  - The user confirmed the bar and border hid and came back on each monitor, and that focusing the other monitor left the full-screen one bar-less.
- **#14:** `winver` logged `floating a window that can't be resized`, arrived as `mode: floating`, and kept its size and position. `dryrun` flagged none of the user's apps.
- **#11** (DISPLAY1 at 150 %, set by the user, then back to 100 %):
  - The bar handled `WM_DPICHANGED` (`dpi=144`) and re-placed itself 42 px tall.
  - Gaps measured 12 px and the border 5 px.
  - A toast was 480×60 at 18 px margins; peek was 1536×371, exactly the scaled sum.
  - Back at 100 %: the bar returned to 28 px, gaps to 8 and the border to 3. DISPLAY2 was unaffected throughout.
- **#20:** unit-tested only. The live session didn't exercise `focus_monitor` onto an empty workspace.
- **Found:**
  - **Slower startup:** the initial scan took 5.1 s and then 1.8 s, against 0.5 s in batch 2. With debug logging, each bar's `ABM_SETPOS` took about 0.5 s, because Explorer broadcasts the work-area change synchronously. Apps reacting to that broadcast then make the scan's synchronous cross-process moves slow (about 0.6 s each for Revu and Explorer). Startup only. Ideas: admit the startup windows first and retile once (the scan retiles after every window, which is quadratic), or register the app bars after the scan.
    - **Fixed at the start of batch 4** (design agreed 2026-12-04; both ideas). `WindowManager::defer_retiles` / `retile_deferred` hold retiles back during a scan and then retile each touched workspace once, so each window moves once. The startup scan and the resume-from-pause resync both use them; resume flushes before bringing a hidden window forward. The bars are created and placed at startup but register as app bars only once the scan has retiled (`bar::register_app_bars`, which the bar thread does in the background). Until then `layout_reserve` leaves room for them, so the layout doesn't move when the work area shrinks. `DWMend running` now logs `scan_ms`.
  - **Win+Up on a tiled window:** it was put back in its tile. Keyboard snapping seems to end in `EVENT_SYSTEM_MOVESIZEEND`, which snaps tiled windows back by design. The border followed it either way. Users may expect Win+Up to maximise. Consider treating a maximise as a monocle-like override, or ignoring a move/size end that leaves the window maximised (#21 touches the drag handling).
    - **Addressed in batch 4's #21:** a move/size end that leaves a tiled window maximised is left alone.
  - **Crash recovery reshuffles the desktop:** after the hard kill, the 4 windows hidden on other workspaces were shown and admitted onto the visible ones. That's existing behaviour, but the user's arrangement is lost; the snapshot could record each window's workspace.
  - **Agent tooling:** Windows 11 Notepad opens new documents as tabs in an existing Notepad window, so `Start-Process notepad` can hand you the user's own window (it did here). Use another app for throwaway test windows.

**Batch 4 (navigation), 2026-12-04:** the startup fix, #22, #21 and #20 on machine B (`92465e3`, `b55b9e8`, `fd3b2cb`, `5580e1a`), then on machine A: a missed `cargo fmt` from #20 (`4e37381`), a debug log of how a drop was classified (`bbe1a8b`), #23 (`16d37ad`), its code-review fix (`fc2f762`) and a crash-recovery fix found while testing it (`48821ba`). Each was checked with fmt, clippy and tests, now 156 + 46 + 14. The final tree passes `cargo +1.91 check --locked` and `cargo deny check` (the same 3 duplicate-crate warnings). Each design was agreed before coding (see the "As built" notes in section 5). #23 had a code review, which found that peek's open state, its grabbed keys and the hidden border could get out of step (fixed in `fc2f762`). Live checks on the release build, on machine A's single monitor:
- **Startup:** `scan_ms` was 46 to 155 with 2 to 6 windows. That's not comparable with batch 3's 5.1 s on machine B's two monitors, which is still unchecked.
- **#21:**
  - `toggle_split` flipped the focused tile's split.
  - `toggle_layout` re-arranged 4 existing tiles (dwindle to spiral and back), keeping their sizes.
  - `balance` gave the 4 tiles the same area to within 0.6 %.
  - The user confirmed: a drop onto another tile swapped the two; dragging an inner edge moved the split to the drop point; dragging an outer edge snapped back; Win+Up left a tile maximised, and Win+Down put it back in its tile.
- **#22:**
  - `workspace next`, `prev` and `back_and_forth` moved between the occupied workspaces 1 and 2 (`prev` from the empty workspace 5 went to 2), all replying `ok`.
  - `workspace_names` drew `1 code` and `2 files`. A key of 12 was reported as a config problem, and an empty name was ignored.
  - `show_layout` drew `[\]`, `[@]` and `[M]`.
  - A posted `WM_MOUSEWHEEL` on the bar: down went to the next workspace and up to the previous one. Two half notches made one step.
- **#20:** cross-monitor needs a second monitor. The stale-foreground filter logged `ignoring a stale foreground change` on most workspace switches and on new windows.
- **#23:**
  - `peek_toggle all` showed workspace 1's and 3's windows in labelled groups, with the focused window highlighted.
  - Hidden windows got DWMend's dark icon cards. A minimised one kept a live thumbnail.
  - Opening peek registered the 8 keys (`extra hotkeys updated registered=8`), and closing it released them.
  - Injected Down/Up/Esc moved the highlight and dismissed peek. Down then Enter switched to workspace 3 and focused the window.
  - The focus border hid while peek was open and came back afterwards.
  - The user confirmed that a click on a cell picked that window.
  - Tab and Shift+Tab weren't tried live.
- **Crash recovery** (`48821ba`): `workspace 3` followed by an immediate hard kill left both newly hidden Explorer windows in the snapshot. The next start logged `shown=4` and managed them again.
- **Found:**
  - **Peek deadlock (fixed before commit):** the first `focus_border::set_suppressed` held its lock while calling `show_around`, which takes the same lock. The main loop hung in `peek_confirm` just after `switch_workspace` had hidden the user's workspace 1 windows (VS Code). After a forced kill, crash recovery showed nothing, because the snapshot hadn't been rewritten since that hide. That gap predates #23 and is what `48821ba` fixes. The user restarted VS Code to get the windows back.
  - **DWM placeholders:** for a window hidden with `SW_HIDE`, DWM sometimes gives a generic light 200×108 thumbnail, and sometimes nothing (0×0, or registration fails). Peek now draws its own card for any hidden window (decided).
  - **Focus sink:** switching to an empty workspace over IPC logged `SetForegroundWindow denied (foreground-lock)`, probably because `dwmendc` held the foreground at that moment. The hotkey path wasn't checked.

**Batch 5 (background and polish), 2026-12-04, on machine A:** #24 and the rest of #26, one commit each: the tray-thread join (`a557d01`), "Start with Windows" (`d8f1e4e`), second launch (`cfa0b55`), held-key repeat (`9d269fe`), the clock (`b9fe6ff`) and virtual desktops (`132dd73`). Each was checked with fmt, clippy and tests, now 158 + 51 + 14. The final tree passes `cargo +1.91 check --locked` and `cargo deny check`. Each design was agreed before coding (see the "As built" notes in section 5). The virtual-desktop change had a code review, which found two bugs, both fixed before the commit:
- A stack member coming back from another desktop took the tile from the member the user had moved on to, which DWMend then hid.
- Resuming from a pause soft-removed every away tile, which lost its place.

Live checks on the release build, on machine A's single monitor:
- **Tray quit:** the log now has `tray thread exited` before `DWMend exited cleanly`. None of the earlier logs had it.
- **Start with Windows:**
  - The user ticked and unticked it from the tray. The log shows `autostart enabled from the tray` (with the release exe's path), then `autostart disabled from the tray`. Whether the two toasts appeared wasn't reported.
  - The registry logic was also run with `dwmendc autostart` (debug build): enable; a Task-Manager-style `03…` StartupApproved value made `status` report "switched off"; `enable` removed that value; `disable` removed both values.
- **Second launch:**
  - `dwmend.exe` exited 0 after 66 ms, and a screenshot caught the "DWMend is already running" toast fading in.
  - `dwmendc.exe` with no arguments printed `dwmend: DWMend is already running` and exited 1.
- **Clock:**
  - With this account's `sShortTime` briefly set to `HH:mm` (and a `WM_SETTINGCHANGE` "intl" broadcast), the bar read `22:30` within 3 s.
  - It read `10:30 PM` again once `h:mm tt` was restored.
- **Held keys** (injected with `keybd_event`, so the repeat presses came from repeated key-downs, not a physical key held down):
  - Alt+Ctrl+L with 4 repeats moved the split 159 px (5 × 32).
  - Alt+F with one repeat toggled monocle once.
- **Virtual desktops** (two Explorer tiles on workspace 5, the split widened by 96 px first):
  - Win+Ctrl+D shell-cloaked both (`DWMWA_CLOAKED` = 2), and both stayed on the workspace.
  - An Explorer window opened on the new desktop had the whole screen.
  - Win+Ctrl+Left put both tiles back exactly where they were, including the widened split.
  - Win+Ctrl+Right gave the new window the whole screen again.
  - Win+Ctrl+F4 moved that window onto desktop 1, where it took half of the tile it had been inserted beside. The log had no warnings.
- **Found:**
  - **Stale cargo build:** once, cargo didn't see an edit to `bsp.rs`. Clippy reported an error in code that was already fixed, and the test count didn't change. Touching the file fixed it. If a new test doesn't appear in the count, touch the files you edited (or `cargo clean -p <crate>`).

**Batch 6 (packaging), 2026-12-04, on machine A:** WiX v7, winget and Scoop, as three commits: `autostart disable --if-this` (`a59fec8`), the WiX v7 MSI (`5c9685a`) and winget plus Scoop (`25e2a4d`). Each design was agreed before coding (see section 5F). Checks:
- **Build checks:** fmt, clippy and tests (158 + 51 + 14, unchanged) passed. `cargo +1.91 check --locked` and `cargo deny check` passed. actionlint 1.7.12 passed on all three workflows.
- **MSI build:**
  - `scripts\build-msi.ps1 -AcceptEula` built the MSI with no warnings.
  - `wix msi validate` raised only ICE91, which is expected for a per-user-only package.
  - The decompiled tables matched the design: the PATH entry, `RemoveAutostart` before RemoveFiles on a full uninstall only, and CloseApplication.
- **Scoop:** `bucket/dwmend.json` validates against Scoop's draft-07 `schema.json`. Its hash for v0.2.1 matches the published `dwmend.exe.sha256`.

Live MSI checks on machine A, all silent (`/qn`, as winget runs them), with test MSIs built from the same code as 0.2.2, 0.2.3 and 0.2.4 through `-Version`:
- **v0.2.1 (WiX v3) → 0.2.2 (v7), with v0.2.1 running:**
  - The upgrade succeeded (exit 0, 42 s). The files, the PATH entry and the `Run` value were all right.
  - But the v0.2.1 daemon kept running from its renamed exe, which MSI scheduled for deletion at reboot. v0.2.1 predates the WM_CLOSE and `WM_ENDSESSION` handling from `f3b6e26`, so neither Restart Manager nor CloseApplication can stop it. Release notes for the next version should say to quit DWMend before upgrading from v0.2.1.
- **0.2.2 → 0.2.3, with the current build running:**
  - It took 3 s, and DWMend logged `reason=SessionEnding` and then `DWMend exited cleanly`.
  - Restart Manager did the closing: in silent mode it sends `WM_QUERYENDSESSION`/`WM_ENDSESSION`. CloseApplication found nothing left to close.
  - `RemoveAutostart` was skipped (an upgrade), and the `Run` value survived.
  - RM then "restarted previously shut down applications". DWMend isn't one of them, because it doesn't call `RegisterApplicationRestart`, so it stays stopped after an upgrade.
- **0.2.3 → 0.2.4 with `MSIRESTARTMANAGERCONTROL=Disable`:** the property only reached the outer install, and the nested removal of the old version still used Restart Manager.
- **Full uninstall, DWMend running, Restart Manager disabled:**
  - CloseApplication's WM_CLOSE alone stopped DWMend: `reason=CloseRequested`, then `DWMend exited cleanly`. This answers the question of whether CloseApplication reaches the hidden helper window.
  - `RemoveAutostart` removed the `Run` value. The install folder, Start Menu shortcut, PATH entry and `HKCU\Software\DWMend` were removed too.
  - It took 29 s, which is MSI's built-in files-in-use wait without Restart Manager.
- **`--if-this` with autostart pointing at `target\release\dwmend.exe`:**
  - Running `autostart disable --if-this` from the installed copy left the entry alone.
  - Uninstalling the MSI also left it alone.
  - Running it from `target\release` removed it.
  - `status --if-this` exited 2.
- The machine was left as it started: nothing installed, no `Run` value, and DWMend not running.

Found:
- **`wix convert` skips windows-1252 files silently:** it exits 0 and changes nothing. Switching the declaration to UTF-8 made it work. The v7 source was then written by hand from its output, because the converter puts each element on one line.

**Batch 7 (verification tooling), 2026-12-04, on machine A:** toast logging (`5d29206`), `DWMEND_HOME` (`cbc60fb`) and the smoke test (`4f3abd2`). Each design was agreed before coding (see section 5G). Checks:
- fmt, clippy and tests (158 + 51 + 14, unchanged) passed.
- `scripts\smoke.ps1` passed all 30 checks against the release build in about 15 s. On this machine startup gives `registered=43 failed=1` and a pause `registered=2 failed=1`.
- It refused to run beside a running DWMend. With `-StopRunning` it quit that copy, passed again and restarted it. The restarted copy logged to the usual `%LOCALAPPDATA%\dwmend`, so the environment had been restored.
- The machine was left with no DWMend running, no `Run` value, no test window and no temp folders.

Found while writing it:
- **WinForms `ShowDialog` ends when DWMend hides the dialog:** a modal form's loop returns once the form is hidden, so the test window's process exited as soon as its rule moved it to workspace 9. `Application.Run` keeps it alive. Apps that use modal dialogs as their main window would do the same. That's a WinForms trait, not a DWMend bug.
- **PowerShell's `-match` ignores case:** "config reloaded" also matched the toast's "Config reloaded", which looked like a double reload. The script matches `daemon: config reloaded`.

**Batch 8 (review fixes and theme), 2026-12-09, on machine A:** a repository review found six issues, fixed as four commits (`98cbd85`, `8cb9aaa`, `0c7fb99`, `2c916d5`), and #27 (follow the Windows theme) was added for 0.3.0. Each design was agreed before coding. Checks: fmt, clippy and tests (now 168 + 51 + 17) passed, as did `cargo +1.91 check --locked`. #27 had a code review, which found two bugs, both fixed before the commit: a single-colour accent on an accent-coloured taskbar made the bar, pill and PAUSED text one colour, and the shipped config's colour examples were the old defaults that migration clears.
- **Review fixes:**
  - **Recovery:** if Windows refuses to show a window, it still counts as hidden, and quitting keeps it in the snapshot instead of deleting the snapshot. A failed write before a hide is retried once; if that fails too, the window is hidden anyway and a one-time warning toast is shown (decided).
  - **IPC:** a connection that sends no request line within 5 s is dropped (`read_line` with a deadline, polling `PeekNamedPipe`), so idle clients can't hold all 16 slots. If the owner-only ACL can't be built, the pipe isn't served until it can be, retrying every 5 s, instead of falling back to the default DACL (decided).
  - **Config:** out-of-range sizes are clamped at parse and reported as config problems (decided): `gap` 0–200, `outer_gap_*` −200–500, `workspace_count` 1–50, `border_width` 0–50, `corner_radius` 0–100, `bar.height` 16–200, peek cells up to 4000, and a NaN or infinite peek ratio falls back to its default.
  - **README:** an upgrade doesn't restart DWMend, and v0.2.1 must be quit before upgrading (batch 6's finding). The release notes still need to say so.
- **Live checks:**
  - `scripts\smoke.ps1` passed all 30 checks after the review fixes (`registered=44 failed=0` on this machine now).
  - #27 in a temp `DWMEND_HOME`, sampling the bar's pixels: with the system theme (dark, gold accent), the bar was `#1C1C1C` with the pill `#FCEA27` (accent light 2). `mode = "light"` gave `#F3F3F3` with `#725A02` (dark 1), and `accent = "#0000FF"` gave a `#0000FF` pill, each applied on reload. A `WM_SETTINGCHANGE("ImmersiveColorSet")` broadcast with nothing changed reached the daemon and changed nothing.
- **Not yet verified:** a real change of mode, accent, accent-on-taskbar or high contrast in Settings while DWMend runs (the code path is checked with a broadcast, and the colours are unit-tested); light mode with toasts and peek on screen.

**Not yet verified:**
- The Notepad fallback for "Open Config File" (Q9). It needs a machine where nothing handles `.toml`, VS Code included. Machine B has VS Code too.
- The MSI with its full UI (a double-click). An upgrade over a running DWMend should show Restart Manager's files-in-use dialog. Silent installs, upgrades and uninstalls were checked in batch 6.
- winget and Scoop installs. winget needs the first release after v0.2.1 and a manual first submission (see section 5F). Scoop isn't installed on machine A; `scoop install dwmend`, `update` and `uninstall` (including the `pre_uninstall` hook's `$cmd` check) are untested.
- Sign-out: the `WM_ENDSESSION` handler waits up to 2 s for DWMend to finish cleaning up.
- Windows of apps running as administrator (needs a UAC prompt). Machine B's June logs show the old build failing on them with "Access is denied"; the fix (leave them alone) is untested live.
- Monitor hot-plug (and the `monitors_changed` event). Machine B's monitors are both 100 %, and docking or undocking wasn't tried. A DPI change on one monitor was tested in batch 3.
- #15's fallback with Explorer not running (the bar reserves its own space), and re-registration after an Explorer restart ("TaskbarCreated").
- Batch 4 on two monitors (machine B): #20's focus, `move` and `move_to_monitor` across monitors, the focus-flicker fix, #21's drop onto a tile on another monitor, and the startup time after `92465e3`.
- #23 at 150 % scaling and on a second monitor, with Tab / Shift+Tab, and with enough windows to make cells shrink below `cell_min_w`.
- Batch 5:
  - Virtual desktops on two monitors, with stacks, and with a window moved to another desktop through Task View rather than a whole desktop switch.
  - Held keys with a physical keyboard.
  - Whether the user saw the tray toggle's toasts.
  - ~~The MSI leaves the `Run` entry behind on uninstall (see #24).~~ Fixed in batch 6 and checked live.

## 2. Working notes

**Commands**

```pwsh
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo deny check                    # needs `cargo install cargo-deny --locked`
cargo +1.91 check --workspace --all-targets --locked   # MSRV; needs `rustup toolchain install 1.91`
cargo build --workspace --release   # quit the daemon first: Windows locks the running exe
.\scripts\build-msi.ps1 -AcceptEula # MSI into target\wix\; needs the .NET 8+ SDK; -Version 0.2.9 for upgrade tests
.\scripts\smoke.ps1 -StopRunning    # live smoke test of target\release in a temp DWMEND_HOME (-KeepHome keeps its log)
.\scripts\update-scoop-manifest.ps1 -Tag v0.3.0   # rewrite bucket\dwmend.json (the release workflow does this)
.\scripts\release-notes.ps1 -Version 0.3.0        # print a version's CHANGELOG.md section (the release body)
```

**Releasing:** add a `## [x.y.z]` section to [CHANGELOG.md](../CHANGELOG.md) (with "Before you upgrade" notes when needed), bump `version` in [Cargo.toml](../Cargo.toml) and run `cargo update --workspace`, run the checks above plus the smoke test, push `main` and wait for CI, then push the `vx.y.z` tag. The release workflow fails early if the changelog has no section for the tag.

**Running it live**
- **Starting it:** `target\release\dwmend.exe` starts the daemon in the background. `dwmendc.exe` with no arguments runs it in the foreground with live logs. Set `RUST_LOG=debug` for more detail.
- **Files:**
  - Config: `%APPDATA%\dwmend\config.toml`, written on first run from [assets/config.toml](../assets/config.toml).
  - Logs: `%LOCALAPPDATA%\dwmend\dwmend.<UTC date>.log`, newest 14 kept (`dwmend.log.<UTC date>` before Q5).
  - Crash-recovery snapshot: `%LOCALAPPDATA%\dwmend\hwnds.json`.
- **Driving it from scripts:** for example `dwmendc cmd "workspace 2"`, `dwmendc cmd toggle_pause`, `dwmendc cmd quit`, `dwmendc query state` or `dwmendc subscribe`. Each connection to `\\.\pipe\DwmendDaemon-v1` sends one JSON line, such as `{"kind":"cmd","action":"workspace 2"}`, `{"kind":"query","topic":"state"}` or `{"kind":"subscribe"}`. Since #18, `cmd` replies once the command has run, with its real result, and `subscribe` streams events (see the README's IPC section).
- **Log lines that confirm behaviour:**
  - `hotkey listener started registered=N`: after a pause, resume or keybinding reload.
  - `config reloaded`: exactly one per save.
  - `app brought a hidden window forward`.
  - `previous session ended uncleanly; showed the windows it had hidden shown=N`.
  - `config is invalid; running on the built-in defaults`.

**Dev machine quirks.** There are two dev machines.

*Machine A* (batches 0, 1, the end of batch 4, and batch 5):
- Another app holds Alt+Shift+R, so the reload hotkey never registers there; startup logs `failed=1` and, since Q11, shows "Hotkey in use elsewhere: ALT+SHIFT+R".
- PowerToys (FancyZones, Keyboard Manager) is running. FancyZones snaps windows that are dragged with Shift held.
- One monitor only: `\\.\DISPLAY1`, 2560×1440 at 100 %.
- The user may have a game running (one went full screen mid-check in batch 4), so expect full-screen state changes in the log.

*Machine B* (batch 2 onwards; checked 2026-12-04):
- **Two monitors**, both at 96 DPI (100 %): `\\.\DISPLAY2` is the primary, 3440×1440 at (0, 0); `\\.\DISPLAY1` is 1920×1200 to its right at (3440, 247), so their tops don't line up. June 2026 logs show it's a docked laptop whose displays come and go.
- **Hotkeys:** all 44 default combos are free. A `RegisterHotKey` probe of each found no conflicts, and earlier runs in June 2026 logged `registered=44 failed=0`. Expect `failed=0` here, not `failed=1`.
- **`.toml`:** same as machine A. `assoc .toml` reports nothing, but VS Code is registered through `OpenWithProgids`, so Q9's Notepad fallback can't be exercised here either.
- **PowerToys** is running, but without FancyZones or Keyboard Manager. Its modules here are Advanced Paste, Always On Top, Color Picker, Peek, PowerToys Run, Text Extractor and Shortcut Guide. None of their hotkeys clash with DWMend's.
- An older DWMend config (June 2026) and `dwmend.log.<date>` logs were already present at the start of batch 2.

**Agent tooling notes** (for an AI-assisted session)
- `Stop-Process` needs a literal `-Id <PID>`. Look the PID up in one call and kill the process in the next.
- Start the daemon from a detached shell so it keeps running between turns.
- PowerShell passes `$null` to a P/Invoke `string` parameter as `""`. To find DWMend's windows, use `EnumWindows` filtered by process rather than `FindWindowW(class, $null)`.
- Don't run cargo in the same parallel batch as file edits.
- `dwmend.exe` is a GUI-subsystem app, so the detached shell that starts it exits at once; the daemon keeps running. Check it with `dwmendc query ping`.
- Every toast is logged since batch 7, as `toast level="…" text="…" shown=…`, so look for that line rather than asking the user. Whether a toast was legible or placed right still needs the user's eye or a screenshot.
- Set `DWMEND_HOME` to a temp folder for live checks that edit the config or need a crash, so the user's config, logs and snapshot stay untouched (the smoke test does this). It doesn't change the pipe or the single-instance mutex, so the user's own DWMend still has to be quit first.
- For a throwaway test window, use a WinForms form run with `Application.Run`, not `ShowDialog`, which closes when DWMend hides it. A rule such as `match.title = "^DWMend smoke test$"` with `action = "workspace"` puts it on a hidden workspace without switching away from the user's.
- `Copy-Item` keeps the source's modification time. Copying an older file back over a source file can leave cargo thinking the crate is fresh, so touch the file afterwards.
- rustfmt writes LF line endings into files it reformats, while the checkout is CRLF (`core.autocrlf=true`). Git normalises both, so the "LF will be replaced by CRLF" warnings are harmless.
- Run `cargo fmt --all -- --check` before each commit; #20's commit went in unformatted.
- Live checks hide the user's real windows whenever DWMend switches away from their workspace. To put a test window on another workspace without switching, `send_to_workspace N` it while it's focused (it is when it first opens). Keep any switch away from the user's workspace short.
- Plain keys can be injected with `keybd_event` from a P/Invoke snippet, e.g. to drive peek once it has grabbed Esc, Enter and the arrows.
- **Held keys:** send repeated key-downs before the key-up to simulate a held key. With `MOD_NOREPEAT`, Windows ignores the repeats.
- **Virtual desktops:** Win+Ctrl+D / Left / Right / F4 can be injected the same way. Read `DWMWA_CLOAKED` (attribute 14) to tell a shell cloak (2) from an app cloak (1).
- **Screenshots:** `System.Drawing`'s `CopyFromScreen` captures the screen (or just the bar's strip) for checking the clock or a toast. Toasts fade in, so one captured straight away is faint.
- **MSI tests:**
  - Run `msiexec` through `Start-Process -Wait -PassThru` with `/qn /l*v <log>`, then search the log for `RESTART MANAGER`, `CloseApplications` and `RemoveAutostart`.
  - The per-user product isn't listed under `HKCU\…\Uninstall`, so uninstall with `msiexec /x <the .msi>` rather than by product code.
  - `dotnet wix msi decompile` shows the built tables.
  - `dotnet wix` only works inside the repo, where the tool manifest is.

## 3. Decisions

Settled on 2026-12-04, after rechecking crate versions, action versions and WiX's status that day. Every recommendation was accepted.

| # | Decision | Options | Decided |
|---|---|---|---|
| D1 | Minimum Rust version | Stay at 1.85, which blocks notify 8.2.2 and later. Or move to 1.88, 1.91 (needed for notify 9) or 1.95 (needed for parking_lot 0.13). | **1.91**, enforced through Q3. Releases already build on current stable (1.100.1 on 2026-12-04). |
| D2 | Keybinding layering (#16) | Keep the user's table replacing the defaults, or layer it over them. | **Layer it**, with `"none"` to unbind and a `$mod` variable. This also removes the "empty table drops every hotkey" hazard. |
| D3 | IPC contract (#18) | Fire-and-forget (today), replying with the real result, or that plus an event stream. | **Real results** on the same `v1` pipe (an additive change), **plus a `subscribe`** request for an event stream. |
| D4 | Focus border tracking (N1) | Hide it during a drag (today), or follow the focused window's location events. | **Follow location events for the focused window only.** That also covers maximise, Win+Arrow and FancyZones. |
| D5 | Fullscreen policy (#13) | What counts as fullscreen, and what to hide. | **A window that covers its monitor and has no caption** leaves the layout (keeping its slot), and the bar and border hide on that monitor. Add a `toggle_fullscreen` action. No `SHQueryUserNotificationState` check for now. |
| D6 | Installer | WiX v3 (no fixes since 2025-02-06), WiX v6 (security fixes until 2027-02-05), WiX v7, or something else. | **WiX v7** via `wix convert` and `wix build`, **plus winget and Scoop** manifests. The OSMF fee only applies to organisations with more than $10k annual revenue. WiX v7 enforces EULA acceptance, so CI must pass `-acceptEula wix7`. |

## 4. Quick wins

Small, low-risk and mostly independent: a good first batch.

| # | Item | Where |
|---|---|---|
| Q1 | **Done** (on 2026-12-04, resolving for Rust 1.91). `cargo update` to the latest compatible versions. This brings a memory-safety fix in crossbeam-channel 0.5.17, soundness fixes in regex 1.13, a stack-overflow fix for malformed input in toml 1.2.3, and a Windows shutdown-deadlock fix in notify 8.2.2. notify 8.2.2 needs Rust 1.88 (see D1). | `Cargo.lock` |
| Q2 | **Done.** `workspace_count` defaults to 5 in code but 10 in the shipped config and the README. Make the code default 10. A test now checks that the code defaults for `[general]`, `[bar]`, `[notifications]` and `[peek]` match the shipped config; no other field had drifted. | `General::default` in [config.rs](../crates/dwmend/src/config.rs) |
| Q3 | **Done.** Enforce the minimum Rust version: add `rust-version.workspace = true` (and the other `workspace.package` fields) to each crate, and switch to `resolver = "3"`. This clears the 5 "unused field" build warnings. `homepage` was dropped instead of inherited, since it equals `repository` and Cargo warns about that (`cargo::redundant_homepage`). | [Cargo.toml](../Cargo.toml) and each crate's manifest |
| Q4 | **Done.** CI updates: <ul><li>Upgrade `actions/checkout` from v4 to v7.</li><li>Upgrade `softprops/action-gh-release` from v2 to v3.</li><li>Fix the workflow comments claiming `dtolnay/rust-toolchain` reads `rust-toolchain.toml`.</li><li>Add `.github/dependabot.yml` covering cargo and GitHub Actions.</li><li>Add a `cargo deny` or `cargo audit` step.</li></ul> Also added: a CI job that runs `cargo +1.91 check --locked`, so the MSRV from Q3 is actually tested (Q3 alone only stops older compilers). cargo-deny runs in its own [deny.yml](../.github/workflows/deny.yml), weekly as well as on push, against [deny.toml](../deny.toml), which covers advisories, licenses, bans and sources for the Windows target. All three workflows pass `actionlint`. | [.github/workflows](../.github/workflows) |
| Q5 | **Done.** Logs: cap how many files are kept (`max_log_files`) and use a `.log` suffix, e.g. `dwmend.2026-12-03.log`, so they open on double-click. Update the README to match. The cap is a constant (14), not a config option, because logging starts before the config is read. Old `dwmend.log.<date>` files are renamed to the new format at startup; the appender's pruning only matches the new names, so they would otherwise be kept forever. | `setup_tracing` in [runtime.rs](../crates/dwmend/src/runtime.rs) |
| Q6 | **Done; checked live.** Create the named pipe with `PIPE_REJECT_REMOTE_CLIENTS`, so the README's "local-only" claim is true. Remote rejection can't be exercised on one machine; local clients still connect (checked live). | `CreateNamedPipeW` in [ipc.rs (platform)](../crates/dwmend-platform/src/ipc.rs) |
| Q7 | **Done.** Add `dwmendc --version` and `dwmendc config check`. The check parses the config, compiles the rules and parses the bindings, and exits non-zero on any error. It also takes an optional path, and reports colours that aren't `#RRGGBB` (the daemon silently falls back for those). #17's unknown-key warnings were added to it in batch 2. | [cli.rs](../crates/dwmend/src/cli.rs), [lib.rs](../crates/dwmend/src/lib.rs) |
| Q8 | **Done; checked live.** Add a `send_to_workspace N` action that moves a window without following it. The state method already exists. Ships unbound; the README suggests `ALT+CTRL+N`. If nothing is left on the source workspace and the target is visible on another monitor, focus stays with the window. | `send_window_to_workspace` in [state/workspaces.rs](../crates/dwmend/src/state/workspaces.rs); `parse_action` in [hotkey.rs](../crates/dwmend/src/hotkey.rs) |
| Q9 | **Done; fallback not exercised.** The tray's "Open config file" does nothing when no app is associated with `.toml` files. Fall back to Notepad. On the dev machine VS Code handles `.toml` through `OpenWithProgids` (`assoc` reports nothing), so the live check opened VS Code and the fallback never ran. | [tray.rs](../crates/dwmend/src/ui/tray.rs) |
| Q10 | **Done; checked live** by killing Explorer. Re-add the tray icon when Explorer restarts, by handling the `TaskbarCreated` registered message. The tray window had to become a hidden top-level window, because message-only windows don't receive that broadcast. It ignores `WM_CLOSE` (taskkill, installers), leaving shutdown to the display-change window, and allows `TaskbarCreated` through UIPI for when DWMend runs elevated. | [tray.rs](../crates/dwmend/src/ui/tray.rs) |
| Q11 | **Done; checked live** (startup and keybinding reload). Show a toast naming any hotkeys that failed to register. Today only the log says so. The toast appears at startup and after a keybinding reload, not on pause/resume or supervisor restarts, where the same combos would fail again. Combos are named as written in the config. A platform test claims a combo and checks `restart` reports it. | `run_listener_thread` in [keyboard.rs](../crates/dwmend-platform/src/keyboard.rs): return the conflicts to the daemon |
| Q12 | **Done.** Replace the literal `\u2014` and `\u00a0` escapes left in Rust comments, e.g. in recovery.rs, daemon.rs and watcher.rs. There were 71, also in Cargo.toml, release.yml and main.wxs, plus four `\"` in comments. main.wxs declares `windows-1252`, so it got ASCII hyphens (including a UTF-8 em dash that was already there). | Cosmetic |

## 5. Backlog

Items #11 to #26 keep their numbers from the original review. N1 was found during the bug-fix session. Sizes: S is about an hour, M about half a day, L a day or more.

### A. Look and feel

**#11 High-DPI scaling (M). Done.** The bar, toasts (fixed at 320×40), peek, gaps and border width are all raw pixels, so the bar is tiny on a 150 to 200 % display. DWMend already reads each monitor's DPI (it appears in `query state`) but doesn't use it.
- Scale per monitor: the bar's height and font, toast size, peek thumbnails, border width and gaps.
- Re-scale on `WM_DPICHANGED` and on display topology changes.
- Files: [ui/bar.rs](../crates/dwmend/src/ui/bar.rs), [ui/toast.rs](../crates/dwmend/src/ui/toast.rs), [ui/peek.rs](../crates/dwmend/src/ui/peek.rs), [focus_border.rs](../crates/dwmend-platform/src/focus_border.rs), [monitor.rs](../crates/dwmend/src/monitor.rs).
- **Done** (batch 3). **As built:**
  - `dpi::scale(px, dpi)` (round to nearest) in [dpi.rs](../crates/dwmend-platform/src/dpi.rs), unit-tested. Configured sizes mean px at 100 % (decided) and are scaled for the monitor they're shown on.
  - **Gaps:** inner and outer, by the workspace's monitor (`monitor_layout_area`, `inner_gap`; unit test with a 96 and a 144 dpi monitor).
  - **Bar:** height = scale(bar.height) per bar (`place_bar`, `layout_reserve(monitor, dpi)`, the app-bar rect). The font follows the physical height; paddings are scaled with `GetDpiForWindow`; the GDI cache holds an entry per (height, dpi, colours). `WM_DPICHANGED` re-places the bar and calls `display_change::notify_changed()` so the daemon re-reads monitors.
  - **Toasts:** a `Metrics::for_dpi` replaces the consts; `ToastSpec.dpi`; one font per DPI. Unit test: at 150 % a toast is 480×60 and wraps the same as at 100 %.
  - **Peek:** padding, gap, bands, highlight and font, plus `cell_min_w`/`cell_max_w`, by `PeekMonitor.dpi`.
  - **Focus border:** width and corner radius by the target's monitor, via the new `monitor::at(rect)` (bounds, work area, dpi), which replaced `rects_for`.
  - **Not scaled:** the bar icon is loaded once with `LR_SHARED` and stretched by `DrawIconEx`, so it may look soft at 150 %+. **Fixed with #27's icon tinting:** each size in use is loaded at that size.

**#12 Even gaps (M). Done.** Two problems:
- **Invisible border:** windows are positioned with a rectangle that includes Windows 11's invisible resize border of about 7 px, so visible gaps vary by up to about 14 px and the focus border isn't centred.
- **Double gaps:** `Rect::inset` applies the gap on every side of every tile, so `gap = 8` leaves 16 px between tiles.

Fix:
- Offset each target rect by the window's invisible border (the difference between `extended_frame_bounds` and the window rect) before applying positions.
- Apply half the inner gap per side.
- Add layout unit tests for the gap maths.
- Files: [rect.rs](../crates/dwmend-layout/src/rect.rs), `BspTree::compute` in [bsp.rs](../crates/dwmend-layout/src/bsp.rs), [defer_pos.rs](../crates/dwmend-platform/src/defer_pos.rs), [dwm.rs](../crates/dwmend-platform/src/dwm.rs).
- **Done** (batch 3). **As built:**
  - **Maths:** `BspTree::compute` insets the work area by half the gap and each leaf by the other half (`GapHalves`: `lead = g/2` on the left/top, `trail = g - lead` on the right/bottom), so tiles are `g` apart and `g` from every edge, on top of `outer_gap_*`. Odd gaps add up exactly. Monocle is inset by `g` too, like a lone tile (decided). Unit tests cover 3 tiles, an odd gap and a lone tile.
  - **Invisible border:** every layout rect is now a visible frame. `defer_pos::apply_positions` and `set_position` measure each window just before moving it (after restoring maximised ones): `GetWindowRect` vs `DWMWA_EXTENDED_FRAME_BOUNDS`, (7, 0, 7, 7) at 100 %. They grow the target by that. A probe confirmed DWM reports it for hidden windows too, so freshly shown workspace windows land right without a cache. Borders outside 0..=64 px, or a failed DWM call, count as none.
  - **Floats:** rects are read with `visual_rect()` (5 places), so they don't creep by 7 px per retile.
  - **#13:** a toggled-fullscreen window's visible frame now exactly covers its monitor.
  - **Known limit:** a window moved onto a monitor with a different DPI is measured at the old DPI, so it may be a few px off until its next retile (revisit with #11).

**#13 Fullscreen awareness (M–L). Done.** Today:
- The always-on-top bar and border draw over full-screen video, F11 browsers and slideshows.
- A window that goes full screen is pulled back into its tile on the next retile.
- Borderless games get tiled when they launch.

Fix:
- Detect full-screen windows: they cover their monitor and have no caption (optionally also check `SHQueryUserNotificationState`).
- Take them out of the layout without forgetting their slot, and hide the bar and border on that monitor.
- Restore both when the window leaves full screen.
- Add a `toggle_fullscreen` action.
- Depends on D5. It needs the location events from N1.
- **Done** (batch 3). **As built** (design agreed 2026-12-04):
  - **Test:** `is_fullscreen_shape` in [window.rs (platform)](../crates/dwmend-platform/src/window.rs): no full `WS_CAPTION`, and the window rect contains the bounds of the monitor it's mostly on. Maximised windows keep their caption, so they never match. Unit-tested.
  - **When:** at admit, on Foreground, when a window comes back (restore/re-show), after resuming from a pause, and on location changes. N1's watch became 8 slots (`WATCH_SLOTS`): the focused window plus every app-fullscreen one, so a video leaving full screen on the other monitor is noticed. Any `LocationChanged` re-checks all watched windows, so the one pending flag still coalesces.
  - **Slot:** `ManagedWindow.fullscreen` is `No`, `App` or `Toggled`. The window stays in the BSP tree or float list; retile (and monocle) skips an `App` one and puts a `Toggled` one at its monitor's bounds. Nothing reflows; leaving full screen retiles it back into its slot.
  - **Hiding:** the border hides while the focused window is full screen (`show_border_around`, now the one place the state module draws it). The bar on a monitor hides (new per-monitor `bar::set_fullscreen_monitors`) while that monitor's workspace has a full-screen window that's its most recently focused (`Workspace.last_focused`). So focusing another window on that workspace brings the bar back, and focus on the other monitor doesn't. The daemon loop recomputes this, and the watch list, at the top of each iteration.
  - **`toggle_fullscreen`:** new action, unbound by default (Alt+Shift+F is Format Document in VS Code); the README suggests `"$mod+SHIFT+F"`. On an app-fullscreen window it fails with "leave it with the app's own key".
  - **IPC:** new `fullscreen_changed {hwnd, fullscreen}` event, after `window_moved` in the diff order, also sent for a window managed while already full screen; `query state` windows gain `"fullscreen"`.
  - **Scope:** managed windows only (decided). An ignored app going full screen still has the bar drawn over it.
  - **Known limits:** a captionless popup in monocle on a monitor with no taskbar, no bar and no outer gaps covers its monitor, so it would count as full screen. (A toggled window's frame sitting ~7 px inside the monitor edges was fixed by #12.)

**#14 Auto-float windows that can't be resized (S). Done.** Installers and wizards, which lack `WS_THICKFRAME`, get forced into tiles they can't fill. Default such windows to floating when they're admitted. Watch for apps with custom title bars that drop `WS_THICKFRAME` but still resize. Files: [filter.rs](../crates/dwmend/src/filter.rs), `admit` in [commands.rs](../crates/dwmend/src/commands.rs).
- **As built** (batch 3):
  - `filter::is_fixed_size`: a full `WS_CAPTION` but neither `WS_THICKFRAME` nor `WS_MAXIMIZEBOX`. Custom-chrome apps that resize by hit-testing are captionless `WS_POPUP` windows, and Chromium/Electron/WinUI keep `WS_THICKFRAME`, so neither matches. Requiring no maximise box also spares a captioned app that dropped the sizing border but can maximise. Unit-tested.
  - `admit` floats such a window at its own size when no rule matched, and logs `floating a window that can't be resized`. Any rule wins; a late `tile` title match now un-floats a window (it used to be a no-op).
  - No config option (decided): a `tile` rule or `toggle_float` overrides it.
  - `dryrun` tags such windows `(floats: can't be resized)`. On machine B none of the open apps (Revu, VS Code, Explorer, Vivaldi) were flagged.

**#15 Register the bar as a Windows app bar (M). Done.** Maximised windows DWMend doesn't manage (such as Spotify, which the default rules ignore) slide under the bar.
- Register each bar with `SHAppBarMessage` (`ABM_NEW`, `ABM_SETPOS`), and unregister it when the bar hides or DWMend exits.
- The OS work area then already excludes the bar, so stop reserving the bar's height in `compose_gaps` ([daemon.rs](../crates/dwmend/src/daemon.rs)). Otherwise it's counted twice.
- **Done** (batch 3). **As built:**
  - New [appbar.rs](../crates/dwmend/src/ui/appbar.rs): each bar is registered (`ABM_NEW`, callback `WM_USER+10`) and placed with `ABM_QUERYPOS` + `ABM_SETPOS` on `ABE_TOP` of its monitor; the window goes where the shell says. It's re-placed on height reloads, bar syncs and `ABN_POSCHANGED`. It's removed (`ABM_REMOVE`) when bars are turned off, when its monitor goes, and at quit. "TaskbarCreated" re-registers it, removing first in case Explorer still knew it. `ABM_SETPOS` is skipped when the shell's rect is unchanged, which stops ping-pong between the two bars. It also sends `ABM_ACTIVATE` / `ABM_WINDOWPOSCHANGED`, as the docs ask.
  - Hiding for a full-screen window (#13) keeps the registration, so tiles don't reflow.
  - **Re-entrancy:** `SHAppBarMessage` waits on Explorer, and the bar's wnd_proc can run inside it. So the bar thread never calls it with its `BARS` lock held; create/sync/resize/visibility/cleanup were restructured to collect under the lock and act after.
  - **Layout:** `compose_gaps` no longer adds the bar. `bar::layout_reserve(monitor)` is 0 for a registered bar. It's the bar height when registration failed (no Explorer) or the monitor's bar isn't created yet (hot-plug), so nothing is laid out under the bar meanwhile. `monitor_layout_area` in state adds it. At startup the bars register only after the initial scan has laid the windows out (batch 4's startup fix), so the first layout uses the reserve, and the work-area change that follows leaves the tiles where they are. Later changes arrive as `SPI_SETWORKAREA`, which already reconciled the monitors.
  - **Toasts:** `build_toast_specs` subtracts `layout_reserve` instead of the bar height.
  - **Quit:** `bar::stop` now waits up to 1 s for the bar thread, so `ABM_REMOVE` runs before the process exits.
  - **Reviewed:** a code review checked the lock order and the work-area feedback loop and found no problems there. It found the two fallback bugs fixed above (a redundant TaskbarCreated, and hot-plug without Explorer).
  - **To check live:** whether a hard kill leaves the reserved strip until Explorer notices.

**N1 Border follows the focused window (S–M). Done.** Today the border hides during a mouse drag or resize and is redrawn on drop. It still goes stale when the focused window changes size any other way: maximise, Win+Arrow snapping, FancyZones moving it after a drop, or the app resizing itself.
- **Cause:** `EVENT_OBJECT_LOCATIONCHANGE` is dropped at the source in [winevent.rs](../crates/dwmend-platform/src/winevent.rs), because it fires on every pixel of movement.
- **Fix:** forward it for the focused window only. The daemon stores that window's handle in an atomic when focus changes, and the hook callback checks it. Then redraw the border on each event; during a drag the border can follow the window live instead of hiding.
- Depends on D4. It is also the basis for #13.
- **Done** (batch 3). **As built:**
  - The hook forwards `EVENT_OBJECT_LOCATIONCHANGE` (`OBJID_WINDOW` only) for one window, held in `winevent::WATCHED`. A `LOCATION_PENDING` flag keeps at most one `LocationChanged` in the channel; `events::handle` clears it before reading the rect, so a drag can't flood the loop and no movement is missed.
  - The daemon sets the watched window at the top of each main-loop iteration from `wm.focused_window` (none while paused): one choke point instead of the ~15 places focus changes. The handler re-checks focus, so a stale value is harmless.
  - The border follows a drag live (decided 2026-12-04) instead of hiding; the drop still retiles or keeps the float.
  - On a side where the window reaches its monitor's work area (maximised, or a tile with no gap) the ring is pulled inside the window, so it never spills onto the neighbouring monitor (`ring_bounds` in [focus_border.rs](../crates/dwmend-platform/src/focus_border.rs), with unit tests). A window already hanging off the monitor is left alone. Uses the new `monitor::rects_for`.

**#27 Follow the Windows theme (M). Done** (batch 8, for 0.3.0). The bar, border, toasts and peek had a fixed dark palette with a sky-blue accent, whatever the Windows theme.
- **As built** (design agreed 2026-12-09; every recommendation accepted):
  - **Reading:** [theme.rs (platform)](../crates/dwmend-platform/src/theme.rs) reads `SystemUsesLightTheme` (the taskbar's mode) and `ColorPrevalence` from `Themes\Personalize`, and the accent shades from `Explorer\Accent\AccentPalette`. If the palette is missing it falls back to DWM's `AccentColor`, with shades blended towards white and black (`from_base`), then to Windows' default blue. High contrast is read with `SPI_GETHIGHCONTRAST` and `GetSysColor`.
  - **Resolving:** [theme.rs](../crates/dwmend/src/theme.rs) `resolve(config, system)` is pure and unit-tested:
    - Dark mode uses accent light 2 and light mode dark 1, as Windows does.
    - The bar takes the taskbar's tone (`#1C1C1C` / `#F3F3F3`), or accent dark 2 of the system palette when "Show accent colour on Start and taskbar" is on in dark mode.
    - Peek uses the flyout surface (`#2C2C2C` / `#F9F9F9`). The border, the pill, the outline of a workspace on another monitor, peek's highlight and info toasts use the accent; warn and error stay amber and red.
    - Text on an accent fill is black or white by brightness.
    - High contrast uses its system colours everywhere.
  - **Config:** new `[theme]` with `mode = "system" | "dark" | "light"` and `accent = "system" | "#RRGGBB"` (a configured accent is used as-is, without shades). Every colour key defaults to empty, meaning "follow the theme", and a set one always wins. Bad `theme.accent` values are config problems.
  - **Migration** (decided): a colour equal to its v0.2 shipped default is cleared at parse (`forget_v02_default_colors`), because v0.2 wrote the full config, colours included, on first run. The shipped config's commented examples avoid those values, and a test uncomments them to check they take effect.
  - **Live updates:** the display-change window turns `WM_SETTINGCHANGE("ImmersiveColorSet")`, `SPI_SETHIGHCONTRAST`, `WM_SYSCOLORCHANGE` and `WM_DWMCOLORIZATIONCOLORCHANGED` into `DisplayEvent::ThemeChanged`. The daemon re-resolves with the current config (kept across reloads) and applies the palette only when it changed.
  - **Not done** (decided): an acrylic or Mica backdrop for the bar. GDI can't draw text over a DWM backdrop, so it needs Direct2D/DirectWrite.
  - **Icon** (added after the first commit, on request): DWMend's icon on the bar and in the tray is recoloured to the accent. The icon is one colour on transparency, so [icon.rs (platform)](../crates/dwmend-platform/src/icon.rs) loads it at the exact size, keeps each pixel's alpha and replaces its colour (`CreateIconIndirect`), keeping the anti-aliasing.
    - **Bar:** it uses the bar's accent shade, or `[bar.colors] icon` if set. Owned icons are cached per (size, colour), and draws hold the cache lock, so a recolour never destroys an icon mid-draw. Each monitor's scaling gets its own size, which also fixes #11's soft icon at 150 %.
    - **Tray:** it uses the accent in the shade for the real taskbar's mode (`SystemUsesLightTheme`), even when `[theme] mode` forces the other. `set_icon_color` posts `WM_TRAY_RECOLOR`, so the tray thread swaps the icon with `NIM_MODIFY`. `TaskbarCreated` (Explorer restart, DPI change) rebuilds it at the new small-icon size.
    - The exe, Start Menu and installer icons are resources and keep the original blue.
    - **Live:** the bar icon sampled `#FBE926` (gold light 2), `#725A02` with `mode = "light"` and red with `accent = "#FF0000"`. Screenshots of the tray overflow showed the tray icon gold, then red after a reload.

**#28 More on the bar (M–L). Done** (batch 8, for 0.3.0; designs agreed 2026-12-09, every recommendation accepted). The user found the layout tag not worth the space and asked what else the bar could show.
- **Layout tag:** kept as `show_layout`, now off by default.
- **Attention:** windows on a hidden workspace have no taskbar button, so a flashing Teams call or chat there went unnoticed.
  - A probe confirmed that `FlashWindowEx` on an `SW_HIDE` window still sends `HSHELL_FLASH` (0x8006) to a shell-hook window.
  - The display-change window calls `RegisterShellHookWindow` and forwards it as `DisplayEvent::Flash(hwnd)`. `WindowManager::window_flashed` records the window in an `attention` set unless it's focused. `note_focus` and `unmanage` clear it.
  - The bar fills a pill with `bar.colors.attention` (`#F7630C`, or inverted window text in high contrast) only while that workspace is hidden (decided: it clears when the window is focused, i3-style).
  - `query state` workspaces gain `"attention"`.
- **Focused window:** its icon (`Window::icon`, asked for only when focus moves) before the title, and dim state tags after it: `full screen` / `maximised`, `floating`. The group is centred; the title is shortened first, then the icon and tags drop if there's under 40 px. Toggles: `show_focused_icon`, `show_window_state`.
- **Clock:** `[bar] time_format` (default `"short"`) and `date_format` (default `"ddd d MMM"`; `""` for none) take `"short"`, `"long"` or a Windows format picture (`GetTimeFormatEx` / `GetDateFormatEx`).
- **Volume** (`show_volume`): [volume.rs (platform)](../crates/dwmend-platform/src/volume.rs) uses Core Audio's `IAudioEndpointVolume` on the bar thread (COM STA). The endpoint is re-read every 5 s to follow device changes, and the level at most every 0.5 s. Scroll over it is ±2 % per notch (elsewhere the wheel still switches workspaces); click mutes.
- **CPU and memory** (`show_system`): [sysinfo.rs (platform)](../crates/dwmend-platform/src/sysinfo.rs), `GetSystemTimes` deltas every 2 s and `GlobalMemoryStatusEx`. Click opens Task Manager.
- **Right side:** now laid out generically from the edge: clock, battery, network, volume, CPU/RAM, PAUSED, 12 px apart. The 1 Hz timer repaints when any of their texts changes (`live_text`).
- **Live:** a screenshot showed every segment. A flashing probe window pinned to workspace 9 lit pill 9 orange, and `query workspaces` reported `attention: true`. The user's own clicks and scrolls (mute, volume to 60 %, Task Manager) worked during the check.
- **Not checked live:** attention clearing on focus (unit-tested); scroll over the bar outside the volume after this change.

### B. Configuration and feedback

**#16 Layer user keybindings over the defaults (M). Done.** A `[keybindings]` table used to replace the defaults wholesale. That caused three problems:
- A partial table silently loses every other binding.
- A config without the table, or an empty file, has no bindings at all, including reload and quit. Now that keybinding hot reload works, saving such a file takes effect immediately.
- New default bindings never reach existing users.

Fix:
- Layer the user's table over the built-in defaults.
- `"none"` unbinds a combo.
- A `$mod` variable (e.g. `[general] mod = "ALT"`, with combos written as `"$mod+H"`) moves every binding off Alt in one line.
- Files: `HotkeyRouter::build` in [hotkey.rs](../crates/dwmend/src/hotkey.rs), [config.rs](../crates/dwmend/src/config.rs), [assets/config.toml](../assets/config.toml), and the README. Depends on D2.
- **As built:**
  - `HotkeyRouter::for_config` layers the user's table over the shipped config's `[keybindings]` (`config::default_keybindings`), matching entries by the combo they resolve to.
  - The shipped table is still listed in full, now written as `$mod+...`, so it's a no-op layer.
  - A bad `mod` (not only modifiers) rejects the whole config, so startup falls back to the defaults and a reload keeps the previous config.
  - The same combo written twice in the user's table is reported, and the sorted-first entry wins.
  - A user entry whose action doesn't parse keeps the default, and is reported.
  - Changing `mod` re-registers the hotkeys.
  - Toasts name combos with `$mod` expanded.
  - No opt-out of the defaults, by decision.

**#17 Show config problems where users will see them (M). Done.**
- **Unknown keys and typos** are silently ignored, because every section uses `#[serde(default)]` and nothing checks for unknown fields. Warn about them in a toast and the log, e.g. with the `serde_ignored` crate, without rejecting the config.
- **Hotkey conflicts** are now toasted (Q11). Bindings that don't parse are still only logged at runtime; `dwmendc config check` (Q7) reports them.
- **Error toasts** are cut to one line with an ellipsis (`DT_END_ELLIPSIS` in [toast.rs](../crates/dwmend/src/ui/toast.rs)). Allow two or three lines, or add "Open log" to the tray.
- **`workspace_count` default** mismatch (Q2): done.
- **As built:**
  - `Config::parse` collects unknown keys through `serde_ignored`, e.g. `unknown key general.gapp` or `unknown key match.exee in rule 2`.
  - `Config::problems()` (moved from cli.rs) lists the non-fatal problems: unknown keys, rules that don't compile, rules with no `match.*` key (new), keybindings that don't parse or repeat a combo, and bad colours.
  - The daemon logs each one as `config problem`, at startup and on every reload. It shows one warning toast, `N config problems: …` or `Config reloaded with N problems: …`, in place of the info toast.
  - `config check` lists the same problems and exits 1.
  - Toasts wrap onto up to 3 lines, growing taller to fit, then end in "…". The text is measured once when the toast is created, and stacks lay out by each toast's height. Toast text is also drawn with `DT_NOPREFIX` now, so `&` isn't eaten.
  - Unknown keys are reported in the order serde visits them, not file order.

**#18 Make IPC trustworthy for scripts (M–L). Done.** `cmd` used to reply `ok` as soon as the command was queued (`Request::Cmd` in [ipc.rs](../crates/dwmend/src/ipc.rs)), so `dwmendc cmd "workspace 42"` reported success even though it failed.
- Pass a reply channel along with the command and answer with the result of running it.
- Add `{"kind":"subscribe"}` to stream JSON events (focus changed, workspace changed, window managed or unmanaged, pause), so third-party bars and scripts can follow DWMend, like komorebi's `subscribe`.
- Keep existing `v1` requests working. Depends on D3.
- **As built** (wire format agreed on 2026-12-04 and documented in the README's IPC section):
  - **`cmd`:** goes to the main loop as an `IpcCommand` and is answered once it has run. Possible replies: `{"ok":true}`; `{"ok":false,"error":…}` for a failure or `"DWMend is paused"`; `{"ok":true,"warnings":[…]}` for a reload with #17 problems. `quit` replies before shutting down.
  - **`subscribe`:** takes an optional `events` filter, and replies `{"ok":true}` followed by flat events tagged by `"event"`. The events are focus, title (focused window only), workspace, window managed/unmanaged/moved, pause, monitors and `config_reloaded`.
  - **How events are made:** [broadcast.rs](../crates/dwmend/src/broadcast.rs) diffs a state snapshot in `publish_bar_state`, so bursts are coalesced. Snapshots are only taken while someone is subscribed.
  - **Slow subscribers:** each gets a 256-event queue and is disconnected when it overflows.
  - **Pipe server:** now multi-instance (16 connections), with a thread per connection. Idle streams check every 2 s that their client is still there.
  - **CLI:** new `dwmendc subscribe [EVENT...]`.
  - **Found while doing this:**
    - **Pipe-instance squatting:** with more than one instance allowed, another process of the same user could create instances of the pipe name and answer clients. Only the owner can create instances, because the DACL is owner-only, so this gives nothing a same-user process couldn't already do. `FILE_FLAG_FIRST_PIPE_INSTANCE` on the first instance would still make the daemon notice if the name is already taken.
    - **Stuck client:** a client that stops reading but never closes the pipe keeps its connection thread blocked in `WriteFile` once the 4 KB pipe buffer fills, holding one of the 16 slots until it closes.

**#19 Wait for config saves to finish:** done. The watcher now reloads once the file has been quiet for 200 ms ([watcher.rs](../crates/dwmend/src/watcher.rs)).

### C. Navigation and layout

**#20 Move across monitors with the same keys (M). Done.** `focus` and `move` stop at the screen edge, `focus_monitor` isn't bound by default, and there's no `move_to_monitor`.
- At an edge, continue onto the neighbouring monitor: focus its nearest tile, or move the window onto its workspace.
- Files: `focus_direction` and `move_focused_direction` in [state/commands.rs](../crates/dwmend/src/state/commands.rs), and `focus_monitor_direction` in [state/monitors.rs](../crates/dwmend/src/state/monitors.rs).
- Needs a second monitor to test. Machine B has two.
- **Found 2026-12-04 (pre-existing): focus is left behind on an empty monitor.** When `focus_monitor` lands on a monitor whose workspace is empty, `focus_monitor_direction` changes `focused_monitor` but keeps `focused_window`, and keyboard focus, on the window on the other monitor. So `close` would close that window, and `query focused` / `focus_changed` name a window that isn't on the focused workspace. Fix: in that case clear the focus like switching to an empty workspace does, with `apply_focus_borders(None)` and `focused_window = None` (the focus sink takes keyboard focus). **Fixed in batch 3**, with a unit test.
- **Seen 2026-12-04: focus flicker.** Switching the other monitor to a workspace with a window produced `focus_changed` events Notepad → the terminal on the first monitor → Notepad within 50 ms. Something briefly takes the foreground back mid-switch. Check whether it's DWMend's own activation order.
- **As built** (batch 4, design agreed 2026-12-04):
  - **`focus <dir>`:** when the tree has nothing that way (`focus_in_direction` is `None`, which includes an empty workspace), `focus_across_monitors` takes the monitor in `dir` (`monitor_in_direction`, factored out of `focus_monitor_direction`) and focuses the window there nearest the focused one's frame (or the monitor's bounds): tiles and floats, centre distance with sideways distance counted double (`nearest_window`; decided over the workspace's last-focused window). An empty workspace there gets the empty-monitor treatment (focus cleared, sink takes the keyboard).
  - **`move <dir>`** (tiled): when `move_in_direction` can't swap, `move_window_across_monitors` moves the window to the next monitor's workspace, inserted with the new `BspTree::insert_beside` on the side it came in from of the nearest tile there (decided), or as the only tile. Focus follows (focused before the retiles, so the border lands on the new tile). Floats still stop at the edge with `move`.
  - **`move_to_monitor <dir>`:** new action, unbound (decided): the same move for the focused window wherever it is; a float is translated by the monitors' offset and then placed within the work area. No monitor that way: no-op.
  - **Flicker:** `events::handle` ignores a `Foreground` event whose window is no longer `GetForegroundWindow()` (logged at debug as `ignoring a stale foreground change`). Cause, as reasoned: hiding the focused window makes Windows activate another (the terminal) before DWMend's `SetForegroundWindow`, and that event was processed after the command. Unconfirmed live.

**#21 Hyprland-style layout controls (M–L). Done.**
- Add `toggle_split` (flip the focused split's direction) and `balance` (even out sizes) in [bsp.rs](../crates/dwmend-layout/src/bsp.rs).
- `toggle_layout` only affects windows inserted afterwards (`set_layout_mode`). Make it re-arrange the existing tiles.
- Dragging a tiled window with the mouse snaps it back. Make a drop onto another tile swap the two, and an edge drag adjust the split ratio (`MoveSizeEnd` in [events.rs](../crates/dwmend/src/events.rs)).
- **As built** (batch 4, design agreed 2026-12-04):
  - **`toggle_split`** flips the axis of the split holding the focused tile (`BspTree::toggle_split`); a lone tile or a float is a no-op. **`balance`** sets each split's ratio to its share of tiles (a stack counts as one), so every tile gets the same area (bspwm's balance; decided over resetting to 50 %). Both are new actions, unbound (decided); the README suggests `$mod+S` and `$mod+=`.
  - **`toggle_layout`** calls the new `BspTree::relayout(mode, area)`: every split's axis is chosen again top down, as `insert` would (dwindle by the split's aspect, spiral by flipping the parent's), keeping the tree's shape, stacks and ratios (decided over a rebuild). `apply_layout_mode_all` (startup, reload) only re-arranges workspaces whose mode differs, so a reload doesn't undo `toggle_split`.
  - **Drops** (`WindowManager::tiled_window_dropped`, from `MoveSizeEnd`): the window's visible frame is compared with its tile by `classify_drag` (4 px slack), a pure function with tests.
    - Same size, moved: dropped on the tile under the pointer (decided over the window's centre). On its workspace the two swap (`tree.swap`, stacks included); on another monitor it joins that workspace, splitting the tile under the pointer (decided), and focus follows. On its own tile or in a gap it snaps back.
    - At most one edge per axis moved: `BspTree::drag_edge` moves the split along each dragged edge so the tile's edge lands where it was dropped, allowing for the gap halves; clamped to 10–90 %. An outer edge has no split and snaps back.
    - Anything else (Aero Snap to a half moves opposite edges), monocle, or unreadable rects: snap back as before.
    - A window still maximised at the end (Win+Up, drag to the top) is left maximised (decided); restoring it returns it to its tile (its normal rect), and the next retile of the workspace un-maximises it as before. This answers batch 3's "Win+Up on a tiled window" finding.
  - New platform helper `window::cursor_pos`.

**#22 Workspace conveniences (M). Done.**
- New actions: `back_and_forth` and next/previous workspace. (`send_to_workspace` was done in Q8.)
- Bar: optional workspace names, mouse-wheel cycling over the bar, and a monocle/layout indicator.
- Files: `parse_action` in [hotkey.rs](../crates/dwmend/src/hotkey.rs), `Command` in [commands.rs](../crates/dwmend/src/commands.rs), [state/workspaces.rs](../crates/dwmend/src/state/workspaces.rs), [ui/bar.rs](../crates/dwmend/src/ui/bar.rs).
- **As built** (batch 4, design agreed 2026-12-04):
  - **Targets:** `workspace`, `move_to_workspace` and `send_to_workspace` take `next`, `prev` or `back_and_forth` in place of N (i3's grammar; decided over new verbs). Commands carry a `WorkspaceTarget`, which `WindowManager::resolve_workspace` turns into a number for the focused monitor (or the bar's), then the existing code runs, so `on_workspace_already_visible` applies as for `workspace N`. All unbound (decided); the README and shipped config suggest ``$mod+` ``, `$mod+COMMA` and `$mod+PERIOD`.
  - **next / prev:** workspaces with windows (any managed window, including minimised ones, like the bar's "occupied"), in number order, wrapping, skipping any shown on another monitor (decided). With nowhere to go they stay put (`ok`).
  - **back_and_forth:** per monitor (decided). `Monitor.previous_workspace` is updated by `note_workspaces`, called next to `note_focus` at the top of each loop iteration, so every way a monitor's workspace changes counts (keys, pills, scroll, swaps, an app bringing a window forward). With none it fails with "no previous workspace on this monitor".
  - **Scroll:** `WM_MOUSEWHEEL` on a bar sends `SwitchWorkspaceOnMonitor(Next/Prev, bar's monitor)` per notch (down = next, as in i3bar); partial touchpad deltas are carried over (`wheel_steps`). It relies on Windows' "scroll inactive windows" setting (on by default), since the bar never takes focus.
  - **Names:** `[general] workspace_names = { 1 = "web" }` (a table keyed by number, `BTreeMap<String, String>`), hot-reloaded into `Workspace.name`. Keys that aren't a workspace number are config problems; empty names are ignored. Named pills read `1 web` (decided) and widen to fit.
  - **Layout tag:** `[bar] show_layout = true` (new segment) draws `[\]`, `[@]` or `[M]` after the pills for the workspace on that bar's monitor (`Workspace::layout`; monocle wins).
  - **IPC:** workspace views in `query state` / `workspaces` gain `name` and `layout` (decided); no new events.

**#23 Peek improvements (M–L). Done.**
- **All-workspaces mode:** windows on hidden workspaces vanish from Alt+Tab and the taskbar, so peek is the natural way to find them. Check first whether DWM thumbnails render for hidden (`SW_HIDE`) windows. If they don't, show an icon and title for those windows.
- **Keys:** Esc, Enter and the arrow keys currently go to the app underneath. Register them as hotkeys while peek is open.
- **Layout:** wrap thumbnails onto more rows. Past about 9 windows on a 1080p screen they run off-screen (`handle_open` in [peek.rs](../crates/dwmend/src/ui/peek.rs)).
- **As built** (batch 4, design agreed 2026-12-04):
  - **Hidden windows:** a probe showed DWM has no live image of an `SW_HIDE` window. Depending on timing it reports a 0×0 source, refuses to register, or gives a generic light 200×108 placeholder. So peek draws a card for every hidden window (decided over DWM's placeholder): a panel blended 12 % from `background` towards `foreground`, with the window's icon. The icon comes from `Window::icon`: `WM_GETICON` (big, small2, small) with a 50 ms `SendMessageTimeoutW`, then the class icon. Any thumbnail with a 0×0 source also falls back to a card. Minimised windows usually keep their last frame.
  - **`peek_toggle all`:** a new argument (decided over a config option or pressing again). It's unbound; the README suggests `$mod+SHIFT+E`. Workspaces are listed in number order, each one starting a new row under a label of its number and name (decided over a flat grid with badges). A workspace's minimised windows, which have left its layout but not the workspace, follow its laid-out ones.
  - **Confirming** a window on a hidden workspace switches to that workspace (decided over moving the window here). A stack member behind another is retiled to the front, and a minimised window is restored. Then `focus_window`.
  - **Layout:** `layout_grid` (pure, unit-tested) picks the widest cell, up to `cell_max_w`, at which every row fits within 80 % of the monitor's height. It goes below `cell_min_w` only when it must, down to half of it. The overlay hugs the grid (at least 360 px wide) and is centred on the monitor.
  - **Keys:** new `keyboard::set_extra` registers extra hotkeys on the listener thread without a restart. They're kept across restarts, and combos in the table win. While peek is open it takes Esc (dismiss), Enter (confirm), the arrows (`step`: left/right through the list, up/down to the nearest cell on the next row, wrapping; on one row up/down act as left/right) and Tab / Shift+Tab (cycle). `$mod+H/J/K/L` move the same way. The new commands are `PeekDismiss`, `PeekNavigate` and `PeekCycle`.
  - **Mouse:** a click picks a cell (decided). The overlay answers `WM_MOUSEACTIVATE` with `MA_NOACTIVATE` and sends `PeekConfirm` over the command channel.
  - **Border:** `focus_border::set_suppressed` keeps the border hidden while peek is open, since both are top-most and the border could cover the overlay (found live). It comes back round the pick once that has focus.
  - **Open state:** `peek::is_open` is a flag that `open` sets and `dismiss` / `confirm` clear, together with the keys and the border. The peek thread always draws the latest request, and only while peek is open (from the code review).
  - Titles are drawn with `DT_NOPREFIX`.

### D. Running in the background

**#24 Tray (S–M). Done.**
- Add a "Start with Windows" toggle. The `autostart` module already has enable, disable and status, but MSI users can't turn autostart on today without a terminal.
- Re-add the icon when Explorer restarts (Q10, done).
- Fall back to Notepad for "Open config file" (Q9, done).
- **Found 2026-12-04: the icon may outlive a quit.** `tray::stop` posts `WM_QUIT`, but the daemon doesn't wait for the tray thread, which removes the icon (`NIM_DELETE`) only once it gets that message. None of the clean exits in the logs has a `tray thread exited` line, so the process probably ends first. Batch 2's clean quit on machine B was the same. That leaves a ghost icon until the mouse passes over it. Fix: join the tray thread with a short timeout on shutdown, like `keyboard::stop_listener`. Pre-existing, not caused by Q10.
- **As built** (batch 5, design agreed 2026-12-04):
  - **Quit:** `tray::stop` waits up to 1 s for the tray thread, like `bar::stop`. The thread logs `tray thread exited` before clearing its id, so the line isn't lost to the exit.
  - **"Start with Windows":**
    - It's a checkable item above Quit. It's ticked only when the `Run` entry exists, points at this `dwmend.exe` (compared case-insensitively, then canonicalised) and isn't switched off (decided).
    - An entry for another copy, such as a dev build or an old install, shows unticked, and clicking re-points it here.
    - Clicking runs `autostart::enable` / `disable` on the tray thread and shows an info toast, "DWMend will start with Windows" or "won't" (decided), or an error toast if it fails.
  - **Switched off in Task Manager or Settings:**
    - `autostart::status` now returns an `Entry { path, switched_off }`. `switched_off` is read from `Explorer\StartupApproved\Run`, where an odd first byte means off. This machine had `01`, `02` and `03`; `02` is on and `03` off, and `01` is taken as off.
    - `enable` and `disable` both delete our StartupApproved value. `dwmendc autostart status` says when the entry is switched off.
  - **Not done:** the MSI doesn't remove the `Run` value on uninstall. It belongs with the WiX v7 work in batch 6.
    - **Done in batch 6:** a full uninstall runs `dwmend.exe autostart disable --if-this` (see F).

**#25 Log files (S).** Done in Q5.

**#26 Small touches. Done.**
- **Commands:** `--version` and `config check` (Q7, done).
- **Second launch:** launching `dwmend.exe` while it's already running shows a "DWMend couldn't start: another dwmend.exe is already running" error dialog ([lib.rs](../crates/dwmend/src/lib.rs)). Ask the running copy to show a toast instead, and exit quietly.
- **Held keys:** holding a resize or move key doesn't repeat, because every binding gets `MOD_NOREPEAT` (`Mods::to_win32` in [keyboard.rs](../crates/dwmend-platform/src/keyboard.rs)). Allow repeat for resize and move actions.
- **Clock:** the bar clock is hard-coded to 12-hour. Follow the system setting via `GetTimeFormatEx`.
- **Virtual desktops:** switching virtual desktops rebuilds layouts. Windows on another desktop are cloaked and taken out of the layout, then reinserted next to the focused tile when they come back. Keep their place in the layout while they're away.
- **Remote pipe clients:** rejected (Q6, done).
- **As built** (batch 5, designs agreed 2026-12-04):
  - **Second launch:**
    - `runtime::ensure_single_instance` returns `None` when the mutex is taken. `run_daemon` then sends `cmd "notify info 'DWMend is already running'"` over the pipe, retrying for up to 2 s in case the first copy is still starting, and returns a typed `daemon::AlreadyRunning`.
    - `lib::run` turns that into the agreed behaviour for each exe (decided). `dwmend.exe` exits 0 silently if the running copy answered, and otherwise shows the old dialog, now saying the copy isn't answering. `dwmendc.exe` prints `dwmend: DWMend is already running` to stderr and exits 1.
  - **Held keys:**
    - The platform table's values are now `Binding { id, repeat }`, and `Mods::to_win32(repeat)` leaves out `MOD_NOREPEAT` when `repeat` is set.
    - `Command::repeats_when_held` covers `focus`, `move`, `resize`, `focus_stack_next` / `prev`, and peek's arrows, Tab and Shift+Tab (decided: all of them, accepting that a held `move` or `focus` carries on across monitors). Every other action runs once per press, including peek's Esc and Enter.
  - **Clock:**
    - `bar::clock_text` formats with `GetTimeFormatEx` in the user's `LOCALE_SSHORTTIME`, the taskbar's format. If that can't be read, it uses the long format with `TIME_NOSECONDS`.
    - The 1 Hz timer repaints when the text changes, not the minute, so a format with seconds works too.
    - The format is read on every tick, so a change in Settings shows within a second. No config option (decided).
  - **Virtual desktops** (option A, decided over remembering a neighbour or keeping an empty slot; shell cloaks only, decided):
    - **The tree:** `BspTree` has an `away` set. `set_away` keeps the leaf, its splits and their ratios. `child_areas` gives a split's whole area to its present side when the other side is all away, and compute, `leaf_rect`, `work_area_in_subtree` and `relayout` all use it.
    - **Operations:** focus never rests on an away tile; it moves to the nearest present one. Navigation goes through compute, so it skips away tiles. Resize, `drag_edge` and `toggle_split` pass over collapsed splits. `balance` counts present tiles only and keeps a collapsed split's ratio. A stack shows a present member, and `hidden_in_stacks` leaves away members alone. Stack cycling, popping and expanding use the shown member.
    - **New windows:** a window inserted while everything else is away splits a present tile if there is one, and never joins a stack that's entirely away.
    - **The daemon:**
      - A `Cloaked` event with `DWM_CLOAKED_SHELL` on a tile calls `window_left_desktop`. App cloaks and floats are soft-removed as before.
      - If the focused window left, focus moves to the tree's new focus. DWMend takes the foreground only when the departed window still had it, which is the case for a window moved away on its own; on a desktop switch Windows activates a window itself.
      - `Uncloaked` on an away tile calls `window_back_on_desktop`. `keep_tree_focus` keeps a returning stack member from taking the tile from the focused window (from the review).
      - `retile_workspace` first reclaims away tiles whose window is no longer shell-cloaked (`reclaim_returned_tiles`), so a desktop switch lays out every returning window in one retile.
      - `resync_after_pause` keeps away tiles, and treats a tile shell-cloaked during the pause as away (from the review).
      - Monocle lays out `present_windows`.
    - **Workspaces:** away windows stay in `all_windows`, so DWMend workspace switches still hide and show them. Peek already listed every window on a workspace.

### E. Dependencies

From the review; rechecked on 2026-12-04 with no changes except the notes below.

| Update | Verdict | Notes |
|---|---|---|
| `cargo update` | Do now (Q1) | The fixes listed in Q1. notify 8.2.2 needs Rust 1.88. |
| notify 9 | **Done** (9.0.0). | 9.0.0 needs Rust 1.91. Our usage compiled unchanged. It drops idle polling, uses larger buffers and surfaces watch errors. A new unit test runs the real watcher on a temp directory: a half-written save reloads once, and sibling files are ignored. Retested live: a half-written save gave exactly one reload, and a keybinding edit hot-reloaded. |
| windows 0.101 | Optional | Released 2026-11-30, needs Rust 1.85. Built from the same API definitions as 0.62; no user-facing gain. |
| dirs 7 | Optional | Only changes a function DWMend doesn't use. |
| parking_lot 0.13 | Skip | Needs Rust 1.95, and DWMend only uses `Mutex`. Moving to `std::sync::Mutex` is the longer-term option. |
| color-eyre, tracing-* | Already latest | — |

No security advisories affected the lockfile at review time. The `cargo deny` or `cargo audit` step from Q4 keeps watch from now on.

### F. CI and release

- Q4: action upgrades, dependabot, a `cargo deny` step and the comment fix.
- **WiX v3** has had no fixes, including security fixes, since February 2025, and the released cargo-wix only supports v3. Move to WiX v7:
  - Convert [main.wxs](../crates/dwmend/wix/main.wxs) with `wix convert`.
  - Build with `wix build` directly in [release.yml](../.github/workflows/release.yml).
  - Retest upgrading over a running DWMend, which exercises `CloseApplication`.
  - Remove the HKCU `Run` value `Dwmend` (and its `StartupApproved` value) on uninstall, now that the tray can create it (#24).
  - WiX v7 enforces acceptance of its OSMF EULA: pass `-acceptEula wix7` to `wix build` in CI (D6). The fee itself only applies to organisations with more than $10k annual revenue.
- Consider winget and Scoop manifests for one-line installs and updates.
- **As built** (batch 6, decisions agreed 2026-12-04; every recommendation accepted):
  - **Toolchain:** `wix` 7.0.1 is pinned in `.config/dotnet-tools.json`. [scripts/build-msi.ps1](../scripts/build-msi.ps1) builds the MSI, for both CI and local builds:
    - It runs `dotnet tool restore`, then adds `WixToolset.Util.wixext` and `WixToolset.UI.wixext` at the tool's version (cached in `.wix\`, git-ignored).
    - It runs `wix build -arch x64 -d Version=… -d BinDir=…`. The version comes from Cargo.toml, with any `-rc.N` suffix dropped, because MSI versions must be numeric; `-Version` overrides it.
    - `-AcceptEula` passes `-acceptEula wix7`.
    - cargo-wix and `[package.metadata.wix]` are gone. The wxs finds the icon and licence through `$(sys.SOURCEFILEDIR)`, so nothing is copied into `target\wix` first.
  - **CI and Dependabot:** CI sets up .NET 8 and builds the MSI after the release build, on every push. Dependabot's `nuget` ecosystem watches the tool manifest.
  - **[main.wxs](../crates/dwmend/wix/main.wxs):**
    - It's v4-schema authoring (`Package Scope="perUser"`, `StandardDirectory`, `ui:WixUI`), and keeps the UpgradeCode and both component GUIDs.
    - The explicit `ALLUSERS`/`MSIINSTALLPERUSER` properties went, since `Scope` covers them.
    - A new `PathEntry` component (its own permanent GUID) appends `[INSTALLDIR]` to the user's PATH (decided).
  - **Autostart on uninstall:** the `RemoveAutostart` custom action is deferred, impersonated and `Return="ignore"`, and runs before RemoveFiles when `REMOVE~="ALL" AND NOT UPGRADINGPRODUCTCODE`. It runs `dwmend.exe autostart disable --if-this`. That new flag (`autostart::disable_if_this`) removes the `Run` and `StartupApproved` values only if the entry points at this copy, switched off or not (decided over an unconditional disable).
  - **Closing a running DWMend:** see section 1 for how Restart Manager and CloseApplication each stop it.
  - **winget** (decided: the MSI as the installer; the first version submitted by hand, later ones automated):
    - The release workflow's `winget` job runs `vedantmgoyal9/winget-releaser@v2` for `MitchellTesch.DWMend` with `installers-regex: '\.msi$'`.
    - It's skipped for prereleases, and does nothing until a `WINGET_TOKEN` secret exists.
    - **Owed by the maintainer, after the next release:**
      1. Fork `microsoft/winget-pkgs`.
      2. Submit the first version with `wingetcreate new <msi url>`.
      3. Once that's merged, add a classic PAT with `public_repo` as the `WINGET_TOKEN` repo secret.
  - **Scoop** (decided: a bucket in this repo):
    - Users add it with `scoop bucket add dwmend https://github.com/mitchell-tesch/dwmend`. Scoop serves `bucket/` from a repo.
    - [scripts/update-scoop-manifest.ps1](../scripts/update-scoop-manifest.ps1) `-Tag vX` downloads the release's exes, hashes them and writes [bucket/dwmend.json](../bucket/dwmend.json). The manifest has:
      - Both exes; dwmendc is left out for a release without it, such as v0.2.1, which the committed manifest points at.
      - A `dwmendc` shim.
      - A "DWMend" shortcut.
      - Notes.
      - `checkver: github`, and `autoupdate` with `$url.sha256` hashes.
      - A `pre_uninstall` hook that runs `autostart disable --if-this` only when `$cmd -eq 'uninstall'`, because `scoop update` runs `pre_uninstall` too.
    - The release workflow's `scoop` job runs the script after each non-prerelease and pushes the result to `main` as `github-actions[bot]`. That needs `main` to accept pushes from `GITHUB_TOKEN`.
    - Scoop refuses to update or uninstall a running app, so the notes and README say to quit DWMend first.
  - **Idea, not decided:** call `RegisterApplicationRestart` (with `RESTART_NO_CRASH | RESTART_NO_HANG | RESTART_NO_REBOOT`), so Restart Manager starts DWMend again after an MSI upgrade.

### G. Verification debt and tooling

- **Manual tests still owed:**
  - The MSI with its full UI. Silent install, upgrade over a running daemon and uninstall were checked in batch 6.
  - Signing out with DWMend running: the log should end with "DWMend exited cleanly".
  - A window running as administrator, which should stay untiled.
  - Multi-monitor hot-plug (docking and undocking) and mixed DPI. Basic two-monitor behaviour was checked on 2026-12-04.
- **Smoke-test script:** add `scripts/smoke.ps1` to automate the live checks done on 2026-12-03 and 2026-12-04 against `target\release`: pause hotkey counts, a half-written save, the bar toggle, crash recovery, a broken config at startup, autostart, `send_to_workspace`, and `config check` exit codes.
  - **Done in batch 7.** **As built** (decisions agreed 2026-12-04; every recommendation accepted):
    - [scripts/smoke.ps1](../scripts/smoke.ps1) runs the release exes with `DWMEND_HOME` set to a temp folder and `RUST_LOG=info`. Each check prints PASS or FAIL. It exits 1 if any failed, and then keeps the folder (as does `-KeepHome`).
    - It refuses to run beside a running DWMend unless `-StopRunning` is passed. That flag quits it with `cmd quit` and starts the same exe again at the end, once the environment is restored.
    - **The 30 checks:**
      - `--version`; `config check` on a good config (exit 0), an unknown key (exit 1) and a syntax error.
      - Startup, with a non-zero `registered=`.
      - A second `dwmend.exe` exits 0 and the running copy toasts; a second `dwmendc.exe` exits 1.
      - `cmd "workspace 42"` exits 1; `notify` logs its toast.
      - Pause keeps 3 hotkeys (registered plus failed), `workspace 2` is refused while paused, and resuming restores the startup count.
      - A save written in two halves 50 ms apart reloads exactly once.
      - An unknown key is logged and toasted.
      - The bar (found by its `DwmendStatusBar` class) hides and shows with `bar_enabled`.
      - **Crash recovery:** a WinForms window titled "DWMend smoke test" is pinned to workspace 9 by a rule, so none of the user's windows are hidden. It's hidden and in `hwnds.json`; it stays hidden after `Stop-Process -Force`; the next start logs `shown=1`.
      - A broken config at startup logs the fallback and an error toast, and saving a fixed one reloads.
      - `autostart enable`, `status` and `disable --if-this` against the real `Run` key, with the user's existing `Run` and `StartupApproved` values saved and put back.
      - A clean quit logs `DWMend exited cleanly`, removes the snapshot and shows the test window.
    - **`send_to_workspace` isn't covered:** it needs the test window focused, and DWMend may not be allowed to take the foreground from a script (batch 4's focus-sink finding). The rule-based `workspace` action covers the same hiding.
    - **[DWMEND_HOME](../crates/dwmend/src/config.rs)** (decided over backing up the real files) makes `config::default_path` `<home>\config.toml` and `config::data_dir` `<home>\logs`, so the logs and snapshot follow. An empty value is ignored, and a relative one is made absolute. The README documents it for testing and portable setups. It doesn't separate the pipe or the mutex, and the autostart entry doesn't carry it.
- **Log toasts:** `ui::toast::show` doesn't log, so a script can't confirm a toast appeared (Q11's had to be confirmed by eye). Log each toast's level and text at `debug`, or at `info` for warnings and errors.
  - **Done in batch 7:**
    - `show` / `show_on` log every toast at info (decided over debug for info toasts, because the smoke test runs at info), as `toast level="info" text="…" shown=true`.
    - The line is logged when the toast is requested, so `shown=false` marks one dropped because notifications are off or the toast thread isn't running.
    - The monitor isn't logged; its id is a long device path.
- **Platform crate tests:** it has one test. Add focused tests where behaviour doesn't need a desktop, e.g. the process start-time and integrity-level helpers run against DWMend's own process.

## 6. Suggested order

1. ~~Commit the bug-fix work and settle D1–D6.~~ Done: committed as `f3b6e26`; decisions settled on 2026-12-04.
2. ~~**Batch 1, quick wins:** Q1–Q12, plus notify 9 if D1 allows it.~~ Done on 2026-12-04 (see section 1).
3. ~~**Batch 2, configuration and feedback:** #16, #17, #18.~~ Done on 2026-12-04 (see section 1).
4. ~~**Batch 3, look and feel:** N1 first, since #13 builds on it; then #13, #12, #14, #15, #11.~~ Done on 2026-12-04, with the #20 empty-monitor focus fix (see section 1).
5. ~~**Batch 4, navigation:** #22, #21, #20, #23.~~ Done on 2026-12-04, with a crash-recovery fix (see section 1). Two-monitor checks are still owed.
6. ~~**Batch 5, background and polish:** #24 and the rest of #26.~~ Done on 2026-12-04 (see section 1). Two-monitor and physical-keyboard checks are still owed.
7. ~~**Batch 6, packaging:** WiX v7, winget and Scoop.~~ Done on 2026-12-04 (see section 1). The first winget submission and the `WINGET_TOKEN` secret are owed by the maintainer after the next release (see section 5F).
8. **Batch 7, verification debt (in progress):**
   - Done: toast logging, `DWMEND_HOME` and `scripts/smoke.ps1` (see section 1).
   - Next: the remaining live checks in section 1's "Not yet verified" list that machine A can do, then platform crate tests.
   - Still owed: the machine B checks, and the `RegisterApplicationRestart` idea in 5F if wanted.
9. ~~**Batch 8, review fixes, #27 (follow the Windows theme) and #28 (more on the bar).**~~ Done on 2026-12-09 (see section 1 and 5A).
10. **Release 0.3.0** (2026-12-09): version bumped, [CHANGELOG.md](../CHANGELOG.md) started (the release workflow now publishes the tag's section as the release body via [scripts/release-notes.ps1](../scripts/release-notes.ps1)), `serde_json` updated to 1.0.157 for RUSTSEC-2026-0649/0650/0659 and the yanked `serde` 1.0.229 replaced. Pre-release checks passed: fmt, clippy, tests (171 + 51 + 19), `cargo +1.91 check`, `cargo deny check`, the MSI build, and the smoke test.
    - **Flaky smoke check:** in 1 of 4 runs, "the clean quit shows the test window" failed while the other 29 checks passed; the run's logs were deleted before they could be compared. In that last session the test window should already be visible (the broken-config start has no rule pinning it), so suspect the window closing or a timing issue in the script rather than the quit path. Rerun with `-KeepHome` when it recurs.
    - **Owed by the maintainer:** the first winget submission and the `WINGET_TOKEN` secret (see 5F).

After each batch, run fmt, clippy and the tests, do a live check with the commands in section 2, and update the README and [assets/config.toml](../assets/config.toml) for any new option or action.
