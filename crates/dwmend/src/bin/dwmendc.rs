//! `dwmendc.exe` — the console build of DWMend, for terminals and scripts.
//!
//! Same commands as `dwmend.exe`, but as a console program the shell waits
//! for it, sees its exit code, and can pipe its output. With no arguments
//! it runs the daemon in the foreground with live logs, which is handy for
//! troubleshooting.

fn main() -> color_eyre::Result<()> {
    dwmend::run(dwmend::Frontend::Console)
}
