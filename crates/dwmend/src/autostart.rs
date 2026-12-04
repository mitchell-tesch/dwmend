//! Per-user autostart registration.
//!
//! Writes / reads / removes a `REG_SZ` value at
//! `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run` so the
//! daemon launches on next sign-in.
//!
//! Per-user (HKCU, not HKLM) means no elevation is required, no installer
//! is needed, and uninstall is a single subcommand or one click in
//! Settings → Apps → Startup. Switching the entry off there (or in Task
//! Manager) keeps the value but marks it under `StartupApproved`; enabling
//! clears that mark again.
//!
//! The recorded command line is the absolute path of the windowless
//! `dwmend.exe` (even when `dwmendc autostart enable` was typed in a
//! terminal), quoted to survive spaces. We deliberately do NOT add CLI
//! flags — running plain `dwmend` invokes the daemon, which is what we
//! want.

use color_eyre::Result;
use color_eyre::eyre::eyre;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SAM_FLAGS, REG_SZ, RegCloseKey,
    RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

/// Registry subkey under HKCU that Windows reads on login.
const RUN_KEY_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Where Task Manager's Startup tab and Settings → Apps → Startup record
/// that the user switched a `Run` entry off. Each value is named after the
/// `Run` value and holds a small binary blob; an odd first byte (`03`)
/// means switched off, an even one (`02`) on. A missing value means on.
const STARTUP_APPROVED_KEY_PATH: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
/// Value name we own under that subkey. Capitalised so it shows in Task
/// Manager's Startup tab with a recognisable label.
const RUN_VALUE_NAME: &str = "Dwmend";

/// The registered autostart entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The executable the `Run` value launches.
    pub path: PathBuf,
    /// Switched off in Task Manager or Settings: the value is still there,
    /// but Windows won't run it at sign-in.
    pub switched_off: bool,
}

impl Entry {
    /// Whether this entry starts this copy of DWMend at sign-in.
    pub fn starts_this_exe(&self) -> bool {
        !self.switched_off && self.is_this_exe()
    }

    /// Whether this entry points at this copy of DWMend, switched off or not.
    fn is_this_exe(&self) -> bool {
        daemon_exe().is_ok_and(|exe| same_path(&exe, &self.path))
    }
}

/// RAII handle that closes the open HKEY on drop. Keeping the close path
/// in `Drop` lets us use `?` freely in the body of each public function
/// without leaking the key on the error path.
struct OpenKey(HKEY);

impl Drop for OpenKey {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from RegOpenKeyExW.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// Enable autostart. The path of the windowless daemon executable is
/// quoted and written to the Run key, and any "switched off" mark left by
/// Task Manager or Settings is cleared, so the entry really runs. Returns
/// the path written so the caller can echo it.
pub fn enable() -> Result<PathBuf> {
    let exe = daemon_exe()?;
    let quoted = quote_path(&exe);

    let key = open_key(RUN_KEY_PATH, KEY_SET_VALUE)?;
    let name = wide(RUN_VALUE_NAME);
    let data = wide_no_terminator(&quoted);
    // SAFETY: `data` is a UTF-16 buffer; we pass its byte length. The
    // Windows registry accepts REG_SZ values either with or without a
    // terminating NUL; we use the no-terminator form because we don't
    // want a stray 0x0000 0x0000 to be visible in regedit.
    let status = unsafe {
        RegSetValueExW(
            key.0,
            PCWSTR(name.as_ptr()),
            None,
            REG_SZ,
            Some(slice_as_bytes(&data)),
        )
    };
    check(status, "RegSetValueExW")?;
    clear_switched_off()?;
    Ok(exe)
}

/// Remove the autostart entry, and any "switched off" mark for it.
/// Already-disabled is success.
pub fn disable() -> Result<()> {
    delete_value(RUN_KEY_PATH)?;
    clear_switched_off()
}

/// Remove the autostart entry only if it points at this copy of DWMend,
/// switched off or not, leaving another copy's entry alone. The MSI runs
/// this on uninstall. Returns whether an entry was removed.
pub fn disable_if_this() -> Result<bool> {
    match status()? {
        Some(entry) if entry.is_this_exe() => disable().map(|()| true),
        _ => Ok(false),
    }
}

/// The registered entry, or `None` if autostart isn't registered.
pub fn status() -> Result<Option<Entry>> {
    let Some(buf) = read_value(RUN_KEY_PATH)? else {
        return Ok(None);
    };
    // REG_SZ values are stored as UTF-16.
    let raw = bytes_to_wide(&buf);
    let mut s = OsString::from_wide(&raw)
        .to_string_lossy()
        .trim_end_matches('\0')
        .to_string();
    // Strip surrounding quotes if present (we wrote them quoted).
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        s = s[1..s.len() - 1].to_string();
    }
    let switched_off = read_value(STARTUP_APPROVED_KEY_PATH)?
        .is_some_and(|blob| blob.first().is_some_and(|b| b & 1 == 1));
    Ok(Some(Entry {
        path: PathBuf::from(s),
        switched_off,
    }))
}

// ---- helpers ---------------------------------------------------------------

/// Forget that the user switched the entry off in Task Manager or Settings.
fn clear_switched_off() -> Result<()> {
    match open_key(STARTUP_APPROVED_KEY_PATH, KEY_SET_VALUE) {
        Ok(_) => delete_value(STARTUP_APPROVED_KEY_PATH),
        // Nothing has ever been switched off on this account.
        Err(_) => Ok(()),
    }
}

/// Delete our value under `key_path`. Already absent is success.
fn delete_value(key_path: &str) -> Result<()> {
    let key = open_key(key_path, KEY_SET_VALUE)?;
    let name = wide(RUN_VALUE_NAME);
    // SAFETY: `name` is a null-terminated UTF-16 string.
    let status = unsafe { RegDeleteValueW(key.0, PCWSTR(name.as_ptr())) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check(status, "RegDeleteValueW")
}

/// Read our value under `key_path` as raw bytes, or `None` if the key or the
/// value doesn't exist.
fn read_value(key_path: &str) -> Result<Option<Vec<u8>>> {
    let key = match open_key(key_path, KEY_READ) {
        Ok(k) => k,
        Err(_) => return Ok(None), // key doesn't even exist
    };
    let name = wide(RUN_VALUE_NAME);
    let mut size: u32 = 0;
    // First call: query the size of the value (in bytes).
    // SAFETY: `name` is null-terminated; passing None for the data pointer
    // with a valid size out-param is the documented size-only query form.
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(name.as_ptr()),
            None,
            None,
            None,
            Some(&mut size),
        )
    };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    check(status, "RegQueryValueExW(size)")?;

    let mut buf: Vec<u8> = vec![0; size as usize];
    let mut got = size;
    // SAFETY: `buf` is initialised to `size` bytes; we pass its pointer
    // and matching size.
    let status = unsafe {
        RegQueryValueExW(
            key.0,
            PCWSTR(name.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut got),
        )
    };
    check(status, "RegQueryValueExW")?;
    buf.truncate(got as usize);
    Ok(Some(buf))
}

/// Whether two paths name the same file: compared case-insensitively, then
/// by their canonical forms (which resolves `..`, short names and links).
fn same_path(a: &Path, b: &Path) -> bool {
    if a.as_os_str().eq_ignore_ascii_case(b.as_os_str()) {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}
/// The executable to launch at sign-in: the windowless `dwmend.exe`. When
/// run from the console build (`dwmendc.exe`), use its sibling instead —
/// registering a console program would open a window at every sign-in.
fn daemon_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| eyre!("current_exe(): {e}"))?;
    let is_console_build = exe
        .file_stem()
        .is_some_and(|stem| stem.eq_ignore_ascii_case("dwmendc"));
    if is_console_build {
        let windowless = exe.with_file_name("dwmend.exe");
        if windowless.exists() {
            return Ok(windowless);
        }
    }
    Ok(exe)
}

fn open_key(key_path: &str, access: REG_SAM_FLAGS) -> Result<OpenKey> {
    let path = wide(key_path);
    let mut key: HKEY = HKEY::default();
    // SAFETY: `path` is a null-terminated UTF-16 string; `key` is a valid
    // out-param.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            None,
            access,
            &mut key,
        )
    };
    check(status, "RegOpenKeyExW")?;
    Ok(OpenKey(key))
}

fn check(status: WIN32_ERROR, op: &str) -> Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(eyre!("{op} failed: WIN32_ERROR({})", status.0))
    }
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn wide_no_terminator(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().collect()
}

fn slice_as_bytes(s: &[u16]) -> &[u8] {
    // SAFETY: u16 is plain bytes; reading it as &[u8] of double the length
    // is valid for the lifetime of `s`. We never alias mutably.
    unsafe { std::slice::from_raw_parts(s.as_ptr() as *const u8, std::mem::size_of_val(s)) }
}

fn bytes_to_wide(b: &[u8]) -> Vec<u16> {
    let n = b.len() / 2;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(u16::from_le_bytes([b[2 * i], b[2 * i + 1]]));
    }
    out
}

fn quote_path(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    if s.starts_with('"') && s.ends_with('"') {
        s
    } else {
        format!("\"{s}\"")
    }
}
