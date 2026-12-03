//! DWMend — Windows 11 tiling window manager.
//!
//! Windowless entry point: no console window opens at sign-in, from the
//! Start menu, or when hotkey tools run `dwmend cmd ...`. `dwmendc.exe` is
//! the console twin for terminals and scripts. Everything else lives in the
//! `dwmend` library.
#![cfg_attr(not(test), windows_subsystem = "windows")]

fn main() -> color_eyre::Result<()> {
    dwmend::run(dwmend::Frontend::Gui)
}
