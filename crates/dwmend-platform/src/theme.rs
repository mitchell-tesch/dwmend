//! The Windows theme DWMend's bar, border, toasts and peek follow: light or
//! dark mode, the accent colour's shades and high contrast.
//!
//! Mode and "Show accent colour on Start and taskbar" are read from the
//! same registry values Settings writes, and the accent shades from
//! `Explorer\Accent\AccentPalette`, the palette the shell draws the taskbar
//! with. Windows broadcasts `WM_SETTINGCHANGE("ImmersiveColorSet")` when any
//! of them change (see [`crate::display_change`]).

use windows::Win32::Graphics::Gdi::{
    COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
    GetSysColor,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::PCWSTR;

const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const ACCENT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
const DWM: &str = r"Software\Microsoft\Windows\DWM";

/// The accent colour's shades, as `COLORREF`s (`0x00BBGGRR`), lightest
/// first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentPalette {
    pub light3: u32,
    pub light2: u32,
    pub light1: u32,
    pub base: u32,
    pub dark1: u32,
    pub dark2: u32,
    pub dark3: u32,
}

impl AccentPalette {
    /// Every shade the same colour, for an accent set in the config.
    pub const fn uniform(color: u32) -> Self {
        Self {
            light3: color,
            light2: color,
            light1: color,
            base: color,
            dark1: color,
            dark2: color,
            dark3: color,
        }
    }

    /// Shades of `base` for when only it is known: blended a quarter, half
    /// and three quarters of the way to white and to black.
    pub fn from_base(base: u32) -> Self {
        fn mix(c: u32, to: u32, quarters: u32) -> u32 {
            let ch = |shift: u32| {
                let (a, b) = ((c >> shift) & 0xFF, (to >> shift) & 0xFF);
                (a * (4 - quarters) + b * quarters) / 4
            };
            ch(0) | (ch(8) << 8) | (ch(16) << 16)
        }
        const WHITE: u32 = 0x00FF_FFFF;
        Self {
            light3: mix(base, WHITE, 3),
            light2: mix(base, WHITE, 2),
            light1: mix(base, WHITE, 1),
            base,
            dark1: mix(base, 0, 1),
            dark2: mix(base, 0, 2),
            dark3: mix(base, 0, 3),
        }
    }

    /// Windows 11's default blue, for when nothing can be read.
    pub const DEFAULT: Self = Self {
        light3: crate::dwm::rgb(0x99, 0xEB, 0xFF),
        light2: crate::dwm::rgb(0x4C, 0xC2, 0xFF),
        light1: crate::dwm::rgb(0x00, 0x91, 0xF8),
        base: crate::dwm::rgb(0x00, 0x78, 0xD4),
        dark1: crate::dwm::rgb(0x00, 0x67, 0xC0),
        dark2: crate::dwm::rgb(0x00, 0x3E, 0x92),
        dark3: crate::dwm::rgb(0x00, 0x1A, 0x68),
    };

    /// Parse `AccentPalette`: eight RGBA entries, the first seven being
    /// light 3 down to dark 3.
    pub fn from_registry_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 28 {
            return None;
        }
        let at = |i: usize| crate::dwm::rgb(bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2]);
        Some(Self {
            light3: at(0),
            light2: at(1),
            light1: at(2),
            base: at(3),
            dark1: at(4),
            dark2: at(5),
            dark3: at(6),
        })
    }
}

/// The system colours high contrast asks apps to use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighContrastColors {
    pub window: u32,
    pub window_text: u32,
    pub highlight: u32,
    pub highlight_text: u32,
    pub gray_text: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemTheme {
    /// "Choose your default Windows mode" is Light (the taskbar's mode,
    /// which can differ from the apps' mode).
    pub light: bool,
    /// "Show accent colour on Start and taskbar" is on.
    pub accent_on_taskbar: bool,
    pub accent: AccentPalette,
    /// `Some` while high contrast is on.
    pub high_contrast: Option<HighContrastColors>,
}

/// Read the current theme. Anything that can't be read falls back to
/// Windows' defaults: dark mode and the default blue accent.
pub fn read() -> SystemTheme {
    let accent = read_binary(ACCENT, "AccentPalette")
        .and_then(|b| AccentPalette::from_registry_bytes(&b))
        .or_else(|| {
            // `AccentColor` is 0xAABBGGRR; its low three bytes are a COLORREF.
            read_dword(DWM, "AccentColor").map(|c| AccentPalette::from_base(c & 0x00FF_FFFF))
        })
        .unwrap_or(AccentPalette::DEFAULT);
    SystemTheme {
        light: read_dword(PERSONALIZE, "SystemUsesLightTheme").is_some_and(|v| v != 0),
        accent_on_taskbar: read_dword(PERSONALIZE, "ColorPrevalence").is_some_and(|v| v != 0),
        accent,
        high_contrast: high_contrast(),
    }
}

fn high_contrast() -> Option<HighContrastColors> {
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: hc is a valid HIGHCONTRASTW with cbSize set, as
    // SPI_GETHIGHCONTRAST requires.
    unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&mut hc as *mut HIGHCONTRASTW).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .ok()?;
    if !hc.dwFlags.contains(HCF_HIGHCONTRASTON) {
        return None;
    }
    // SAFETY: GetSysColor takes any index and has no other preconditions.
    let sys = |i| unsafe { GetSysColor(i) };
    Some(HighContrastColors {
        window: sys(COLOR_WINDOW),
        window_text: sys(COLOR_WINDOWTEXT),
        highlight: sys(COLOR_HIGHLIGHT),
        highlight_text: sys(COLOR_HIGHLIGHTTEXT),
        gray_text: sys(COLOR_GRAYTEXT),
    })
}

fn read_dword(subkey: &str, value: &str) -> Option<u32> {
    let (subkey, value) = (wide(subkey), wide(value));
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: both names are null-terminated UTF-16; data and size are
    // valid out-params of the sizes given.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(data)
}

fn read_binary(subkey: &str, value: &str) -> Option<Vec<u8>> {
    let (subkey, value) = (wide(subkey), wide(value));
    let mut buf = vec![0u8; 64];
    let mut size = buf.len() as u32;
    // SAFETY: both names are null-terminated UTF-16; buf has `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    buf.truncate(size as usize);
    Some(buf)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dwm::rgb;

    #[test]
    fn parses_the_accent_palette() {
        let bytes = [
            0xFD, 0xF5, 0x66, 0x00, 0xFC, 0xEA, 0x27, 0x00, 0xB1, 0x9B, 0x03, 0x00, 0x88, 0x74,
            0x02, 0x00, 0x72, 0x5A, 0x02, 0x00, 0x56, 0x3A, 0x01, 0x00, 0x35, 0x15, 0x00, 0x00,
            0x88, 0x17, 0x98, 0x00,
        ];
        let p = AccentPalette::from_registry_bytes(&bytes).unwrap();
        assert_eq!(p.light2, rgb(0xFC, 0xEA, 0x27));
        assert_eq!(p.base, rgb(0x88, 0x74, 0x02));
        assert_eq!(p.dark3, rgb(0x35, 0x15, 0x00));
        assert_eq!(AccentPalette::from_registry_bytes(&bytes[..20]), None);
    }

    #[test]
    fn shades_a_lone_accent_colour() {
        let p = AccentPalette::from_base(rgb(0x00, 0x80, 0xFF));
        assert_eq!(p.base, rgb(0x00, 0x80, 0xFF));
        assert_eq!(p.light2, rgb(0x7F, 0xBF, 0xFF));
        assert_eq!(p.dark2, rgb(0x00, 0x40, 0x7F));
    }
}
