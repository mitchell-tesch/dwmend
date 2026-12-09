<p align="center">
  <img src="assets/icon.png" alt="DWMend logo" width="128" height="128" />
</p>

# DWMend — Tiling Window Manager for Windows 11

[![CI](https://github.com/mitchell-tesch/dwmend/actions/workflows/ci.yml/badge.svg)](https://github.com/mitchell-tesch/dwmend/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
![Platform: Windows 11](https://img.shields.io/badge/platform-Windows%2011-0078d6)
![MSRV](https://img.shields.io/badge/rustc-1.91%2B-orange?logo=rust)

A lightweight (and opinionated) tiling window manager for Windows 11, inspired by
[Hyprland](https://hyprland.org/) and [komorebi](https://github.com/LGUG2Z/komorebi). A mend for the DWM.

## Features

- **Lightweight** — single daemon binary.
- **No elevation, no console window** — runs as a normal user, invisibly in the background: `dwmend.exe` has no console window, and `dwmendc.exe` is its console twin for terminals and scripts. Tick **Start with Windows** in the tray menu (or run `dwmend autostart enable`) to launch DWMend at sign-in through an HKCU `Run` entry; untick it (or `dwmend autostart disable`) to remove it. Windows of apps running as administrator are left alone, because Windows doesn't let a non-elevated process move or hide them.
- **Dynamic tiling** — Binary Space Partition (BSP) approach. Two layout modes: **dwindle** (aspect-ratio splits, default) and **spiral** (alternating axis splits). Switch globally via `[general] layout = "spiral"` in config or per-workspace via the `toggle_layout` action, which re-arranges the workspace's tiles. `toggle_split` flips the split holding the focused tile and `balance` gives every tile the same area. Tiles are exactly `gap` pixels apart and from the screen edges, measured between the windows' visible frames (Windows 11's invisible resize borders are allowed for).
- **Mouse** — drag a tiled window by its title bar onto another tile to swap the two, or onto another monitor to move it there. Drag a tile's edge or corner to resize the split beside it. Maximising a tiled window (Win+Up, or dragging it to the top of the screen) keeps it maximised until you restore it or the workspace's layout next changes.
- **Global workspace pool** — 10 named workspaces; `Alt+#` (where # is the workspace number) brings a workspace to the focused monitor (swapping it from whichever monitor was showing it). `Alt+Shift+N` moves the focused window *and* follows focus to the target workspace. `workspace back_and_forth` returns to the workspace the monitor showed before, and `workspace next` / `prev` step through the workspaces that have windows. When an app brings forward a window on another workspace (you click a link and your browser lives on workspace 3, or you restore a minimised window from the taskbar), DWMend switches you to it, or moves it to you with `[general] on_hidden_window_activated = "move_here"`.
- **Status bar** — thin GDI bar on each monitor showing workspace pills (active / visible-elsewhere / occupied / empty), the focused window's icon, title and state (`floating`, `full screen`, `maximised`) centred on the bar, and on the right CPU and memory use, the volume, network, battery and the date and time. **Click a pill to switch that monitor's workspace**, or scroll over the bar to step through its workspaces with windows. Scroll over the volume to change it and click it to mute; click CPU/RAM for Task Manager. When a window on a hidden workspace flashes for attention (a call, a chat), its workspace's pill lights up until you focus that window — its taskbar button is gone while the workspace is hidden. `[bar] time_format` and `date_format` take `"short"`, `"long"` or a Windows format picture such as `"HH:mm:ss"` or `"ddd d MMM"`. Name workspaces with `[general] workspace_names = { 1 = "web" }` and their pills read `1 web`. Colours, height, and per-segment toggles (including a dwm-style layout tag, `show_layout`, off by default) are configurable under `[bar]`. The bar registers with Windows as an app bar, like the taskbar, so maximised windows DWMend doesn't manage (such as Spotify) stop below it instead of sliding under it.
- **Active tile focus border** — thick overlay frame in your accent colour around the focused window. It follows the window when it's maximised, snapped (Win+Arrow), dragged, or resizes itself, and stays on the window's monitor.
- **Full-screen aware** — when an app goes full screen (an F11 browser, a full-screen video, a borderless game), DWMend leaves its size alone, and the bar and focus border get out of the way on that monitor until it leaves full screen or you focus another window there. Its tile is kept for when it comes back. The `toggle_fullscreen` action makes any window cover its monitor.
- **Virtual desktops** — DWMend's workspaces span Windows' virtual desktops. When you switch desktops (or move a window to another one), each tile whose window has gone gives up its space to the tiles still showing, and gets its old place back, split sizes included, when the window returns.
- **Stack containers** — group multiple windows into one tile. `Alt+G` is smart: with two tiles side-by-side it merges them into a stack on the first press; with a single tile it converts it to a 1-member stack so subsequent windows pile in. `Alt+[` / `Alt+]` cycle through. `Alt+Shift+G` pops the focused member back out into its own tile. The bar shows a `[2/3]` indicator next to the focused title when applicable.
- **Floating window keyboard control** — `Alt+Shift+H/J/K/L` translates the focused float by 32 px; `Alt+Ctrl+H/J/K/L` resizes the matching edge by 32 px. Floats also stay wherever you drag them with the mouse, including onto another monitor.
- **Window rules** — match by `exe` / `class` / `title` regex; actions are `ignore`, `float` (floats at the app's own size), `tile`, `manage` (tile windows DWMend normally skips, such as owned or tool windows), or `workspace = N` to pin matching apps to a specific workspace at launch (without stealing the user's focus). Rules also re-check apps that set their title a moment after opening. Windows that can't be resized, such as installers and wizards, float at their own size unless a `tile` rule says otherwise.
- **Window peek** — `Alt+E` opens a sticky-mode picker overlaying live DWM thumbnails of every window on the focused workspace, wrapping onto more rows as needed; `peek_toggle all` (unbound) shows every workspace's windows, a labelled group each. Windows on a hidden workspace appear as a card with their icon. While it's open, the arrow keys or your `Alt+H/J/K/L` focus keys move the highlight, Tab / Shift+Tab step through the list, Enter or `Alt+Enter` (or a click) focuses the window, switching to its workspace if needed, and Esc or `Alt+E` closes it. Configurable under `[peek]`.
- **Notification toasts** — transient pop-ups for config reloads, keybinding failures, pause toggles, and layout mode flips. Click-through, never steal focus. Configurable under `[notifications]`. Scripts can fire their own via `dwmend cmd "notify info 'Build complete'"`.
- **TOML config + hot reload** — gaps, colours, rules, **keybindings**, bar theme/segments/height (and turning the bar on or off), **notification colours/TTL**, **peek theme** all update on save. If the config has an error when DWMend starts, it runs on the built-in defaults and shows the error; saving a fixed config applies it. Mistakes DWMend can work around, such as misspelt keys, bindings that don't parse or bad colours, are shown in a warning toast and the log whenever the config loads.
- **IPC** — named-pipe server at `\\.\pipe\DwmendDaemon-v1`. Use `dwmendc cmd "focus left"` from PowerShell, or `dwmend cmd "focus left"` from AutoHotKey / StreamDeck (no console window flashes up), to drive the daemon; `dwmendc query state` introspects it. Commands report whether they worked, and `dwmendc subscribe` streams focus, workspace and window events for scripts and third-party bars (see [IPC](#ipc)).
- **Crash recovery** — if the daemon crashes or is force-killed, starting it again makes the windows it had hidden visible again; `dwmendc restore` does the same on demand.
- **High-DPI aware** — the bar, toasts, peek, focus border and gaps are sized for each monitor's scaling, and follow a scaling change. Pixel sizes in the config are at 100 % scaling (so `gap = 8` is 12 px on a 150 % monitor).
- **Follows the Windows theme** — the bar takes the taskbar's colour (light or dark, or the accent colour when "Show accent colour on Start and taskbar" is on), and the focus border, the focused workspace's pill, DWMend's icon on the bar and in the tray, peek's highlight and info toasts use your accent colour. High contrast uses its system colours. Changing any of these in Settings re-colours DWMend straight away. `[theme] mode = "dark"` or `"light"` and `accent = "#RRGGBB"` override Windows, and any colour set under `[bar.colors]`, `[notifications.colors]`, `[peek]` or `focused_border_color` wins over the theme. A colour still at the value v0.2 and earlier wrote into every new config (such as `background = "#1E1E2E"`) counts as unset, so existing configs follow the theme too; pick a slightly different value to keep the old look.

## Install

Every option is per-user. None of them needs administrator rights. See [CHANGELOG.md](CHANGELOG.md) for what's changed in each release, and what to do before upgrading.

**winget** (from v0.3.0, once it's in the winget catalogue):

```pwsh
winget install MitchellTesch.DWMend
```

This installs the MSI below, silently.

**Scoop:**

```pwsh
scoop bucket add dwmend https://github.com/mitchell-tesch/dwmend
scoop install dwmend
```

This installs the two exes, adds a "DWMend" Start Menu shortcut and puts `dwmendc` on your PATH. Quit DWMend (tray → Quit) before `scoop update` or `scoop uninstall`. Scoop refuses to touch a running app.

**MSI installer:**

1. Download `dwmend.msi` from the [latest release](https://github.com/mitchell-tesch/dwmend/releases/latest).
2. Double-click it. It installs to `%LOCALAPPDATA%\Programs\dwmend\`, adds that folder to your PATH (so `dwmendc` works in new terminals) and adds a Start Menu shortcut. There's no UAC prompt.
3. To install silently from a script: `msiexec /i dwmend.msi /qn`.

Upgrading closes a running DWMend cleanly first, and autostart carries over. DWMend doesn't start again by itself afterwards: start it from the Start Menu, or sign out and back in if it starts with Windows. Upgrading from v0.2.1 or earlier is the exception: those versions can't be closed by the installer, so quit DWMend (tray → Quit) before upgrading, or the old copy keeps running until you sign out. To uninstall, use *Settings → Apps*. Uninstalling also removes the "Start with Windows" entry if it starts the installed copy. Your config in `%APPDATA%\dwmend` is kept.

**Portable executable** (no installer):

1. Download `dwmend.exe` from the [latest release](https://github.com/mitchell-tesch/dwmend/releases/latest), plus `dwmendc.exe` if you want to drive DWMend from a terminal.
2. Drop them anywhere on disk (in the same folder) and run `dwmend.exe`.

Every artifact ships with a matching `.sha256` for verification:

```pwsh
(Get-FileHash -Algorithm SHA256 .\dwmend.msi).Hash.ToLower()
# compare against the contents of dwmend.msi.sha256
```

## Build

Requires:
- Rust stable on `x86_64-pc-windows-msvc`
- Visual Studio Build Tools or VS with the C++ workload + Windows 11 SDK
- A Developer PowerShell (`Launch-VsDevShell.ps1 -Arch amd64`)

```pwsh
cargo build --release
```

The release binaries are `target\release\dwmend.exe` (the windowless daemon, ~3 MB) and `target\release\dwmendc.exe` (the same program built as a console app, for terminals and scripts).

To build the MSI locally, you need the .NET 8 SDK or later. The script fetches the [WiX Toolset v7](https://wixtoolset.org/) version pinned in `.config\dotnet-tools.json`. WiX v7 asks you to accept its [Open Source Maintenance Fee EULA](https://wixtoolset.org/osmf/): `-AcceptEula` accepts it for the build. The fee only applies to organisations with more than $10k annual revenue.

```pwsh
cargo build --workspace --release
.\scripts\build-msi.ps1 -AcceptEula      # writes target\wix\dwmend.msi
```

To check a build live, run `.\scripts\smoke.ps1` after `cargo build --release`. It starts the build with `DWMEND_HOME` pointing at a temporary folder, so your own config and logs aren't touched. It then checks startup, IPC commands, pause, config reloads, the bar, crash recovery and autostart, and prints PASS or FAIL for each. Quit DWMend first, or pass `-StopRunning` to have the script quit it and start it again afterwards.

## Run

`dwmend.exe` runs without a console window. `dwmendc.exe` takes the same commands but is a console program, so use it in terminals and scripts: the shell waits for it, sees its exit code and can pipe its output. `dwmend.exe` suits hotkey tools such as AutoHotKey or StreamDeck, where a console window would flash up on every command.

```pwsh
# Start the daemon in the background. Starting it again while it's running
# just shows a "DWMend is already running" toast.
.\target\release\dwmend.exe

# Or run it in the foreground with live logs, for troubleshooting
.\target\release\dwmendc.exe

# Diagnostic: print what would be managed without touching anything
.\target\release\dwmendc.exe dryrun

# Recover after a hard crash (starting the daemon again also does this)
.\target\release\dwmendc.exe restore

# Launch on sign-in (per-user; no elevation; uninstall with `autostart disable`).
# Always registers the windowless dwmend.exe, the same as the tray's
# "Start with Windows". `enable` also switches the entry back on if it was
# switched off in Task Manager or Settings, and `status` says if it was.
# `disable --if-this` only removes an entry that starts this copy; the MSI
# runs it on uninstall.
.\target\release\dwmendc.exe autostart enable
.\target\release\dwmendc.exe autostart status
.\target\release\dwmendc.exe autostart disable

# Drive the running daemon over IPC. `cmd` waits for the command to run and
# exits 1 if it failed (e.g. "workspace 42" when there are 10).
.\target\release\dwmendc.exe cmd "focus left"
.\target\release\dwmendc.exe cmd "workspace 3"
.\target\release\dwmendc.exe cmd "notify info 'Build complete'"
.\target\release\dwmendc.exe query state
.\target\release\dwmendc.exe query focused

# Print events as JSON lines until DWMend quits (all events, or just those named)
.\target\release\dwmendc.exe subscribe
.\target\release\dwmendc.exe subscribe focus_changed workspace_changed

# Check a config for mistakes before (or after) saving it; exits 1 on problems:
# syntax errors, unknown (misspelt) keys, rules and keybindings that don't
# parse, colours that aren't #RRGGBB, and sizes out of range (which DWMend
# clamps, e.g. gap to 0..200).
# Without a path it checks %APPDATA%\dwmend\config.toml.
.\target\release\dwmendc.exe config check
.\target\release\dwmendc.exe config check .\my-config.toml

# Version and help
.\target\release\dwmendc.exe --version
.\target\release\dwmendc.exe help
```

On first launch a default config is emitted to
`%APPDATA%\dwmend\config.toml`. Logs go to
`%LOCALAPPDATA%\dwmend\dwmend.<date>.log`, one file per day (UTC); the
newest 14 are kept. Every toast is logged too, as a `toast` line with its
level and text, even with notifications switched off.

To keep everything in one folder instead, for a test run or a portable
setup, set `DWMEND_HOME`. The config is then `%DWMEND_HOME%\config.toml`,
and the logs and crash-recovery snapshot go in `%DWMEND_HOME%\logs`. It
doesn't let two copies run at once, and the autostart entry doesn't carry
it, so a copy started at sign-in uses the usual folders.

## Default hotkeys

These use `Alt`, the default `$mod`. Set `[general] mod = "SUPER"` (or any modifiers, such as `"ALT+SHIFT"`) to move them all at once.

| Combo | Action |
|---|---|
| `Alt+H/J/K/L` | focus left/down/up/right (carries on to the next monitor at the edge) |
| `Alt+Shift+H/J/K/L` | move focused tile (onto the next monitor at the edge), or translate a float by 32 px |
| `Alt+Ctrl+H/J/K/L` | resize 32 px (tiled split or floating edge) |
| `Alt+1`..`Alt+0` | switch to workspace 1..10 |
| `Alt+Shift+1`..`Alt+Shift+0` | move focused window to workspace and follow it |
| `Alt+T` / `Alt+F` / `Alt+W` | toggle float / monocle / close |
| `Alt+G` | smart toggle stack (merge with sibling, or 1-member fallback) |
| `Alt+Shift+G` | pop focused stack member back out into its own tile |
| `Alt+]` / `Alt+[` | cycle to next / previous stack member |
| `Alt+P` | pause/resume **DWMend** (while paused, DWMend leaves windows alone and releases all its hotkeys except pause, reload and quit, so combos like `Alt+F` reach your apps; resuming picks up anything that changed) |
| `Alt+Shift+R` / `Alt+Shift+Q` | reload config / quit |
| `Alt+E` | open / dismiss the window-peek picker |
| `Alt+Enter` | confirm the peek selection (focus highlighted window) |
| Arrows, Tab, Enter, Esc | while peek is open: move, step, confirm, dismiss (released again when it closes) |
| Bar pill click | switch the clicked bar's monitor to that workspace |
| Scroll over a bar | next / previous workspace with windows on that bar's monitor (down / up) |

Holding down a `focus`, `move`, `resize` or `focus_stack_next` / `focus_stack_prev` combo repeats it at your keyboard's repeat rate, as do the arrows and Tab in peek. Every other action runs once per press.

Your `[keybindings]` table is layered over these defaults rather than replacing them:

```toml
[keybindings]
"$mod+SHIFT+T" = "toggle_layout"   # add a binding
"ALT+H"        = "focus right"     # replace a default (same keys as $mod+H)
"$mod+W"       = "none"            # unbind a default
```

Entries match by the keys they resolve to, so `"ALT+H"` replaces the default `"$mod+H"` while `mod` is `ALT`. Deleting a line from your config doesn't unbind it; use `"none"`. A missing or empty `[keybindings]` table keeps every default, and default bindings added in later versions reach existing configs. Writing the same combo twice in your table (e.g. `"$mod+H"` and `"ALT+H"`) is reported by `dwmendc config check`.

The `toggle_layout` action (Dwindle ↔ Spiral on the focused workspace, re-arranging its tiles and keeping their sizes) ships unbound; add a combo such as `"$mod+SHIFT+T" = "toggle_layout"` to wire it up. So do `toggle_split` (flip the focused tile's split between side by side and one above the other) and `balance` (every tile on the workspace gets the same area), e.g. `"$mod+S" = "toggle_split"` and `"$mod+=" = "balance"`.

`send_to_workspace N` also ships unbound. It moves the focused window to workspace N without following it, so you stay where you are. For example, `"$mod+CTRL+1" = "send_to_workspace 1"`; it also works from scripts as `dwmendc cmd "send_to_workspace 3"`.

`workspace`, `move_to_workspace` and `send_to_workspace` also take `next`, `prev` or `back_and_forth` in place of a number, unbound by default:
- `next` / `prev` go to the next or previous workspace that has windows, in number order and wrapping round, skipping any shown on another monitor. With nowhere to go they do nothing. Scrolling over the bar does the same for that bar's monitor (if it doesn't, check that *Settings → Bluetooth & devices → Mouse → Scroll inactive windows when hovering over them* is on).
- `back_and_forth` goes back to the workspace the focused monitor showed before, however it changed; pressed again, it returns.

For example ``"$mod+`" = "workspace back_and_forth"``, `"$mod+COMMA" = "workspace prev"` and `"$mod+PERIOD" = "workspace next"`.

With more than one monitor, `focus` and `move` carry on across the edge of the screen: focus goes to the nearest window on the next monitor, and a tile moves onto that monitor's workspace, beside the nearest tile there. `move_to_monitor <left|right|up|down>` (unbound) moves the focused window to the next monitor wherever it is in the layout, floats included (they keep their place relative to the monitor); for example `"$mod+CTRL+SHIFT+L" = "move_to_monitor right"`.

`peek_toggle all` (unbound) opens peek with the windows of every workspace, grouped by workspace in number order and labelled with its number and name. Picking a window on a hidden workspace brings that workspace to the focused monitor. For example `"$mod+SHIFT+E" = "peek_toggle all"`.

`toggle_fullscreen` ships unbound too (`Alt+Shift+F` is a common app shortcut, such as Format Document in VS Code); bind it with, say, `"$mod+SHIFT+F" = "toggle_fullscreen"`. It makes the focused window cover its whole monitor, title bar and all, with the bar and border hidden there; again puts it back in its tile. A window the app itself made full screen has to leave it the app's way (F11, Esc), so `toggle_fullscreen` reports an error for it.

If any binding fails to register (because another app already claimed it),
**DWMend** shows a warning naming it, at startup and after a keybinding
reload, and logs it. That binding does nothing until the other app lets go
of it or you pick a different combo.

> **Existing configs**: DWMend only writes the default config on first run. New options (the `[bar]` section, `[notifications]`, `[peek]`, `general.layout`, `general.on_hidden_window_activated`, `general.mod`, `general.workspace_names`, `bar.show_layout`, the `workspace = N` and `manage` rule actions) won't be present in your existing `%APPDATA%\dwmend\config.toml` — add them manually. The defaults match the previous hard-coded values, so omitting them keeps the old behaviour. New default keybindings need no edits, since your table is layered over the defaults. Keybinding edits ARE picked up by `Alt+Shift+R` (the listener thread is torn down and respawned with the new table).

## IPC

`dwmendc cmd`, `query` and `subscribe` talk to the daemon over the named pipe `\\.\pipe\DwmendDaemon-v1`, which other programs can use directly. Each connection sends one JSON request on one line, and gets JSON lines back:

| Request | Reply |
|---|---|
| `{"kind":"cmd","action":"workspace 3"}` | Sent once the command has run. `{"ok":true}` if it ran, otherwise `{"ok":false,"error":"..."}`: for example `"workspace 42 does not exist"`, or `"DWMend is paused"` for commands that pause blocks. `reload_config` replies `{"ok":true,"warnings":[...]}` when the config loaded with problems. Actions use the `[keybindings]` grammar. |
| `{"kind":"query","topic":"state"}` | `{"ok":true,"data":...}`. Topics: `state`, `monitors`, `workspaces`, `focused`, `ping`. |
| `{"kind":"subscribe"}`, optionally with `"events":["focus_changed",...]` | `{"ok":true}`, then one event per line until either side closes the pipe. |

Events are flat JSON objects tagged by `"event"`:

```json
{"event":"focus_changed","hwnd":132456,"title":"README.md - Code","exe":"Code.exe","workspace":1,"monitor_id":"..."}
{"event":"title_changed","hwnd":132456,"title":"..."}
{"event":"workspace_changed","monitor_id":"...","workspace":3,"previous":1}
{"event":"window_managed","hwnd":132456,"title":"...","class":"...","exe":"...","workspace":1,"mode":"tiled"}
{"event":"window_unmanaged","hwnd":132456}
{"event":"window_moved","hwnd":132456,"workspace":3,"previous":1}
{"event":"fullscreen_changed","hwnd":132456,"fullscreen":true}
{"event":"pause_changed","paused":true}
{"event":"monitors_changed","monitors":[...]}
{"event":"config_reloaded","warnings":[...]}
```

- **`focus_changed`** fires when the focused window, workspace or monitor changes. Its window fields are `null` when the focused workspace is empty.
- **`title_changed`** is for the focused window only.
- **`fullscreen_changed`** fires when a window goes full screen or leaves it, whether the app did it or `toggle_fullscreen`, and when a window that's already full screen is managed. `query state` also gives each window a `"fullscreen"` flag.
- **`monitors_changed`** carries the same objects as `query monitors`.
- **Workspaces** in `query state` and `query workspaces` have a `"name"` (`null` when unnamed), a `"layout"`: `"dwindle"`, `"spiral"` or `"monocle"`, and `"attention"`: whether a window there flashed for attention and hasn't been focused since.
- **Coalescing:** events describe the net change since the last update, so a quick burst of changes may arrive as one event.
- **Slow subscribers:** one that stops reading is disconnected once 256 events are waiting. Resubscribe, and use `query state` to catch up.
- **Connections:** up to 16 can be open at once. A connection that hasn't sent its request line within 5 s is closed.

## Privacy

Personal-use software. No code signing, no telemetry.
The IPC pipe only accepts connections from your own user account on this machine; remote (network) clients are rejected.
See `assets/config.toml` for the full set of options.

## Workspace layout

| Crate | Purpose |
| --- | --- |
| [`crates/dwmend-platform`](crates/dwmend-platform) | Thin `unsafe` Win32 wrappers (windows, monitors, hooks, DWM, DPI, focus border, IPC pipe transport) |
| [`crates/dwmend-layout`](crates/dwmend-layout)   | Pure-Rust BSP layout engine — no Windows deps, unit-tested |
| [`crates/dwmend`](crates/dwmend)          | Daemon library + thin binaries (`dwmend` windowless, `dwmendc` console): state, config, hotkeys, event loop, status bar, tray icon |
