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
- **No elevation, no console window** — runs as a normal user, invisibly in the background: `dwmend.exe` has no console window, and `dwmendc.exe` is its console twin for terminals and scripts. `dwmend autostart enable` writes an HKCU `Run` entry so the daemon launches on next sign-in. `dwmend autostart disable` removes it. Windows of apps running as administrator are left alone, because Windows doesn't let a non-elevated process move or hide them.
- **Dynamic tiling** — Binary Space Partition (BSP) approach. Two layout modes: **dwindle** (aspect-ratio splits, default) and **spiral** (alternating axis splits). Switch globally via `[general] layout = "spiral"` in config or per-workspace via the `toggle_layout` action.
- **Global workspace pool** — 10 named workspaces; `Alt+#` (where # is the workspace number) brings a workspace to the focused monitor (swapping it from whichever monitor was showing it). `Alt+Shift+N` moves the focused window *and* follows focus to the target workspace. When an app brings forward a window on another workspace (you click a link and your browser lives on workspace 3, or you restore a minimised window from the taskbar), DWMend switches you to it, or moves it to you with `[general] on_hidden_window_activated = "move_here"`.
- **Status bar** — thin GDI bar on each monitor showing workspace pills (active / visible-elsewhere / occupied / empty), the focused window title centred on the bar and a clock / battery / network indicators on the right. **Click a pill to switch that monitor's workspace.** Colours, height, and per-segment toggles are configurable under `[bar]`.
- **Active tile focus border** — thick configurable-colour overlay frame around the active tile.
- **Stack containers** — group multiple windows into one tile. `Alt+G` is smart: with two tiles side-by-side it merges them into a stack on the first press; with a single tile it converts it to a 1-member stack so subsequent windows pile in. `Alt+[` / `Alt+]` cycle through. `Alt+Shift+G` pops the focused member back out into its own tile. The bar shows a `[2/3]` indicator next to the focused title when applicable.
- **Floating window keyboard control** — `Alt+Shift+H/J/K/L` translates the focused float by 32 px; `Alt+Ctrl+H/J/K/L` resizes the matching edge by 32 px. Floats also stay wherever you drag them with the mouse, including onto another monitor.
- **Window rules** — match by `exe` / `class` / `title` regex; actions are `ignore`, `float` (floats at the app's own size), `tile`, `manage` (tile windows DWMend normally skips, such as owned or tool windows), or `workspace = N` to pin matching apps to a specific workspace at launch (without stealing the user's focus). Rules also re-check apps that set their title a moment after opening.
- **Window peek** — `Alt+E` opens a sticky-mode picker overlaying live DWM thumbnails of every window on the focused workspace. Cycle with your normal `Alt+H/L` focus keys (the daemon intercepts them while peek is up); `Alt+Enter` commits, `Alt+E` again dismisses. Configurable under `[peek]`.
- **Notification toasts** — transient pop-ups for config reloads, keybinding failures, pause toggles, and layout mode flips. Click-through, never steal focus. Configurable under `[notifications]`. Scripts can fire their own via `dwmend cmd "notify info 'Build complete'"`.
- **TOML config + hot reload** — gaps, colours, rules, **keybindings**, bar theme/segments/height (and turning the bar on or off), **notification colours/TTL**, **peek theme** all update on save. If the config has an error when DWMend starts, it runs on the built-in defaults and shows the error; saving a fixed config applies it. Mistakes DWMend can work around, such as misspelt keys, bindings that don't parse or bad colours, are shown in a warning toast and the log whenever the config loads.
- **IPC** — named-pipe server at `\\.\pipe\DwmendDaemon-v1`. Use `dwmendc cmd "focus left"` from PowerShell, or `dwmend cmd "focus left"` from AutoHotKey / StreamDeck (no console window flashes up), to drive the daemon; `dwmendc query state` introspects it.
- **Crash recovery** — if the daemon crashes or is force-killed, starting it again makes the windows it had hidden visible again; `dwmendc restore` does the same on demand.

## Install

Two distribution options. Both are user-mode — neither needs administrator rights.

**MSI installer** (recommended for most users):

1. Download `dwmend.msi` from the [latest release](https://github.com/mitchell-tesch/dwmend/releases/latest).
2. Double-click. Installs to `%LOCALAPPDATA%\Programs\dwmend\` and adds a Start Menu shortcut. No UAC prompt; uninstalls cleanly via *Settings → Apps*.
3. Silent install for scripts: `msiexec /i dwmend.msi /qn`.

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

To build the MSI locally (requires the [WiX Toolset 3.14](https://wixtoolset.org/docs/wix3/) on PATH and `cargo install cargo-wix`):

```pwsh
cargo build --workspace --release

# Stage the binder inputs into target\wix\ — cargo-wix runs light.exe
# from there and doesn't add the wxs source dir as a binder path, so
# License.rtf / dwmend.ico must be alongside the linker's CWD.
New-Item -ItemType Directory -Force -Path target\wix | Out-Null
Copy-Item crates\dwmend\wix\License.rtf target\wix\License.rtf -Force
Copy-Item assets\icon.ico              target\wix\dwmend.ico   -Force

cargo wix -p dwmend --no-build --output target\wix\dwmend.msi
```

## Run

`dwmend.exe` runs without a console window. `dwmendc.exe` takes the same commands but is a console program, so use it in terminals and scripts: the shell waits for it, sees its exit code and can pipe its output. `dwmend.exe` suits hotkey tools such as AutoHotKey or StreamDeck, where a console window would flash up on every command.

```pwsh
# Start the daemon in the background
.\target\release\dwmend.exe

# Or run it in the foreground with live logs, for troubleshooting
.\target\release\dwmendc.exe

# Diagnostic: print what would be managed without touching anything
.\target\release\dwmendc.exe dryrun

# Recover after a hard crash (starting the daemon again also does this)
.\target\release\dwmendc.exe restore

# Launch on sign-in (per-user; no elevation; uninstall with `autostart disable`).
# Always registers the windowless dwmend.exe.
.\target\release\dwmendc.exe autostart enable
.\target\release\dwmendc.exe autostart status
.\target\release\dwmendc.exe autostart disable

# Drive the running daemon over IPC
.\target\release\dwmendc.exe cmd "focus left"
.\target\release\dwmendc.exe cmd "workspace 3"
.\target\release\dwmendc.exe cmd "notify info 'Build complete'"
.\target\release\dwmendc.exe query state
.\target\release\dwmendc.exe query focused

# Check a config for mistakes before (or after) saving it; exits 1 on problems:
# syntax errors, unknown (misspelt) keys, rules and keybindings that don't
# parse, and colours that aren't #RRGGBB.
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
newest 14 are kept.

## Default hotkeys

These use `Alt`, the default `$mod`. Set `[general] mod = "SUPER"` (or any modifiers, such as `"ALT+SHIFT"`) to move them all at once.

| Combo | Action |
|---|---|
| `Alt+H/J/K/L` | focus left/down/up/right |
| `Alt+Shift+H/J/K/L` | move focused tile (or translate float by 32 px) |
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
| Bar pill click | switch the clicked bar's monitor to that workspace |

Your `[keybindings]` table is layered over these defaults rather than replacing them:

```toml
[keybindings]
"$mod+SHIFT+T" = "toggle_layout"   # add a binding
"ALT+H"        = "focus right"     # replace a default (same keys as $mod+H)
"$mod+W"       = "none"            # unbind a default
```

Entries match by the keys they resolve to, so `"ALT+H"` replaces the default `"$mod+H"` while `mod` is `ALT`. Deleting a line from your config doesn't unbind it; use `"none"`. A missing or empty `[keybindings]` table keeps every default, and default bindings added in later versions reach existing configs. Writing the same combo twice in your table (e.g. `"$mod+H"` and `"ALT+H"`) is reported by `dwmendc config check`.

The `toggle_layout` action (Dwindle ↔ Spiral on the focused workspace) ships unbound; add a combo such as `"$mod+SHIFT+T" = "toggle_layout"` to wire it up.

`send_to_workspace N` also ships unbound. It moves the focused window to workspace N without following it, so you stay where you are. For example, `"$mod+CTRL+1" = "send_to_workspace 1"`; it also works from scripts as `dwmendc cmd "send_to_workspace 3"`.

If any binding fails to register (because another app already claimed it),
**DWMend** shows a warning naming it, at startup and after a keybinding
reload, and logs it. That binding does nothing until the other app lets go
of it or you pick a different combo.

> **Existing configs**: DWMend only writes the default config on first run. New options (the `[bar]` section, `[notifications]`, `[peek]`, `general.layout`, `general.on_hidden_window_activated`, `general.mod`, the `workspace = N` and `manage` rule actions) won't be present in your existing `%APPDATA%\dwmend\config.toml` — add them manually. The defaults match the previous hard-coded values, so omitting them keeps the old behaviour. New default keybindings need no edits, since your table is layered over the defaults. Keybinding edits ARE picked up by `Alt+Shift+R` (the listener thread is torn down and respawned with the new table).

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
