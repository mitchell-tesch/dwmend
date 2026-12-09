# Changelog

User-facing changes in each release. Releases before 0.3.0 are described on the [GitHub releases page](https://github.com/mitchell-tesch/dwmend/releases).

## [0.3.0] - 2026-12-09

### Before you upgrade

- **From v0.2.1: quit DWMend first** (tray → Quit). v0.2.1 can't be closed by the installer, so it would keep running from its old location until you sign out.
- **An upgrade doesn't restart DWMend.** Start it again from the Start Menu, or sign out and in if it starts with Windows.
- **Colours now follow your Windows theme.** Colours in your config that are still at the values DWMend used to write into every new config (such as `[bar.colors] background = "#1E1E2E"`) are treated as unset, so they follow the theme too. To keep the old look, change such a value slightly.
- **Keybindings now add to the defaults** instead of replacing them. A partial `[keybindings]` table keeps every other default; use `"none"` to unbind a combo.
- **`cmd` over IPC now replies with the command's real result**, so a script may now see `{"ok":false,"error":...}` where it used to see `ok`.
- **Two executables:** `dwmend.exe` no longer opens a console window; use `dwmendc.exe` in terminals and scripts.
- Log files are now named `dwmend.<date>.log`, and the newest 14 are kept.

### Looks

- **Follows the Windows theme:** light or dark mode, your accent colour, "Show accent colour on Start and taskbar", and high contrast, changing live with Settings. The bar takes the taskbar's colour, and the focus border, the focused workspace's pill, DWMend's icon on the bar and in the tray, peek's highlight and info toasts use the accent. `[theme] mode` and `accent` override Windows, and any colour set in the config wins.
- **Sized for each monitor's scaling:** the bar, toasts, peek, focus border and gaps.
- **Even gaps:** tiles are exactly `gap` pixels apart and from the screen edges, measured between the windows' visible frames.
- **Full screen:** apps that go full screen (F11, video, borderless games) keep their size, and the bar and border get out of the way on that monitor. New `toggle_fullscreen` action.
- The focus border follows the window when it's maximised, snapped, dragged or resizes itself.

### Status bar

- **Attention:** when a window on a hidden workspace flashes (a call, a chat), its workspace's pill lights up until you focus the window.
- The focused window's icon before its title, and its state (`floating`, `full screen`, `maximised`) after it.
- The date with the time, in your Windows formats or your own (`[bar] time_format`, `date_format`).
- **Volume:** scroll over it to change it, click to mute. **CPU and memory use:** click for Task Manager.
- Workspace names (`[general] workspace_names`), scrolling over the bar to step through workspaces, and a layout tag (`show_layout`, off by default).
- Registers as a Windows app bar, so maximised windows DWMend doesn't manage stop below it.

### Tiling and navigation

- `focus` and `move` carry on across monitor edges; new `move_to_monitor` action.
- `toggle_split`, `balance`, and `toggle_layout` now re-arranges the existing tiles.
- Drag a tile onto another to swap them, or onto another monitor to move it there; drag a tile's edge to resize the split.
- Workspace targets `next`, `prev` and `back_and_forth`; new `send_to_workspace` action.
- Tiles keep their place while their window is on another virtual desktop.
- Holding a focus, move or resize key repeats it.
- Windows that can't be resized (installers, wizards) float at their own size.
- When an app brings forward a window on a hidden workspace, DWMend switches to it (or moves it to you with `on_hidden_window_activated = "move_here"`).

### Peek

- `peek_toggle all` shows every workspace's windows. The grid wraps onto more rows. Arrow keys, Tab, Enter, Esc and clicks work while it's open.

### Configuration and scripting

- `$mod` in keybindings (`[general] mod`) moves every binding off Alt in one line.
- Mistakes such as misspelt keys, bad bindings, bad colours and out-of-range sizes are shown in a toast and the log, and by `dwmendc config check`.
- `dwmendc subscribe` streams focus, workspace and window events; `query state` reports workspace names, layouts and attention.
- `dwmendc --version`. `DWMEND_HOME` keeps the config, logs and crash snapshot in one folder.

### Install and background

- **Installs:** a Scoop bucket in this repository, and winget (`MitchellTesch.DWMend`) once it's accepted into the winget catalogue. The MSI now puts `dwmendc` on your PATH and removes the "Start with Windows" entry on uninstall.
- **Tray:** a "Start with Windows" toggle, and the icon comes back when Explorer restarts.
- Launching DWMend again shows "DWMend is already running" instead of an error.

### Fixes

- Starting DWMend after a crash shows the windows the crashed session had hidden, including ones hidden just before the crash.
- Windows of apps running as administrator are left alone.
- Pausing releases every hotkey except pause, reload and quit, and resuming catches up on window changes. Keybinding changes now take effect on save.
- A broken config at startup falls back to the defaults and shows the error, instead of stopping DWMend.
- The IPC pipe only accepts your own user account on this machine, and drops clients that send nothing. `serde_json` is updated to 1.0.157 for its fixes for malformed and deeply nested JSON.

[0.3.0]: https://github.com/mitchell-tesch/dwmend/compare/v0.2.1...v0.3.0
