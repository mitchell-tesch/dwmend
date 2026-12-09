//! DWMend's own icon, recoloured: the embedded icon is one colour on a
//! transparent background, so keeping each pixel's alpha and replacing its
//! colour gives the same anti-aliased shape in any colour (the accent, for
//! the bar and tray).

use windows::Win32::Foundation::HINSTANCE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
    GetDC, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, GetIconInfo, HICON, ICONINFO, IMAGE_ICON, LR_DEFAULTCOLOR,
    LoadImageW,
};
use windows::core::PCWSTR;

/// The resource id `crates/dwmend/build.rs` embeds the icon under.
pub const APP_ICON_ID: u16 = 1;

/// The app icon at `size` px in `color` (a `COLORREF`), as a raw `HICON`
/// the caller owns and frees with [`destroy`]. `None` if it can't be made.
pub fn tinted_app_icon(size: i32, color: u32) -> Option<isize> {
    // SAFETY: GetModuleHandleW(None) returns the running EXE.
    let hinst = HINSTANCE(unsafe { GetModuleHandleW(None) }.ok()?.0);
    // MAKEINTRESOURCE: a numeric id cast to a pointer.
    let name = PCWSTR(APP_ICON_ID as usize as *const u16);
    // SAFETY: hinst is the EXE; name is a numeric resource id. Without
    // LR_SHARED the icon is ours to destroy.
    let original =
        unsafe { LoadImageW(Some(hinst), name, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) }.ok()?;
    let original = HICON(original.0);
    let tinted = recolor(original, color);
    // SAFETY: original came from LoadImageW without LR_SHARED.
    let _ = unsafe { DestroyIcon(original) };
    tinted
}

/// The shell's small icon size (the notification area's) at the system DPI.
pub fn small_icon_size() -> i32 {
    use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
    use windows::Win32::UI::WindowsAndMessaging::SM_CXSMICON;
    // SAFETY: both calls have no preconditions.
    match unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) } {
        0 => 16,
        size => size,
    }
}

/// Free an icon from [`tinted_app_icon`].
pub fn destroy(icon: isize) {
    if icon != 0 {
        // SAFETY: the caller passes an icon it owns and no longer uses.
        let _ = unsafe { DestroyIcon(HICON(icon as *mut _)) };
    }
}

fn recolor(icon: HICON, color: u32) -> Option<isize> {
    let mut info = ICONINFO::default();
    // SAFETY: icon is valid; info is a valid out-param. The two bitmaps it
    // returns are ours to delete.
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let result = recolor_bitmaps(&info, color);
    // SAFETY: both bitmaps came from GetIconInfo and are only used above.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
    }
    result
}

fn recolor_bitmaps(info: &ICONINFO, color: u32) -> Option<isize> {
    if info.hbmColor.is_invalid() {
        return None; // a monochrome icon has no colour bitmap to recolour
    }
    let mut bm = BITMAP::default();
    // SAFETY: hbmColor is a valid bitmap; bm is sized for a BITMAP.
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(info.hbmColor.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight);
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    // SAFETY: a screen DC is only used for the format conversions below.
    let hdc = unsafe { GetDC(None) };
    // SAFETY: pixels holds w*h 32-bit pixels, as bmi describes.
    let rows = unsafe {
        GetDIBits(
            hdc,
            info.hbmColor,
            0,
            h as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    let result = if rows == h && tint(&mut pixels, color) {
        new_icon(hdc, &bmi, &pixels, info.hbmMask)
    } else {
        None
    };
    // SAFETY: hdc came from GetDC(None) above.
    unsafe { ReleaseDC(None, hdc) };
    result
}

fn new_icon(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    bmi: &BITMAPINFO,
    pixels: &[u8],
    mask: HBITMAP,
) -> Option<isize> {
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: bmi describes a 32-bpp top-down DIB; bits receives its
    // buffer.
    let dib =
        unsafe { CreateDIBSection(Some(hdc), bmi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        // SAFETY: dib came from CreateDIBSection.
        let _ = unsafe { DeleteObject(HGDIOBJ(dib.0)) };
        return None;
    }
    // SAFETY: the DIB's buffer is exactly pixels.len() bytes (same
    // dimensions and format), and doesn't overlap `pixels`.
    unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len()) };
    let info = ICONINFO {
        fIcon: true.into(),
        hbmMask: mask,
        hbmColor: dib,
        ..Default::default()
    };
    // SAFETY: info holds two valid bitmaps; CreateIconIndirect copies them.
    let icon = unsafe { CreateIconIndirect(&info) };
    // SAFETY: dib was only needed for the copy above.
    let _ = unsafe { DeleteObject(HGDIOBJ(dib.0)) };
    icon.ok().map(|i| i.0 as isize)
}

/// Set every pixel of 32-bit BGRA `pixels` to `color` (a `COLORREF`),
/// keeping its alpha. False if no pixel has any alpha, i.e. the image has
/// no alpha channel to keep and recolouring would make it a solid square.
fn tint(pixels: &mut [u8], color: u32) -> bool {
    let (r, g, b) = (color as u8, (color >> 8) as u8, (color >> 16) as u8);
    let mut any_alpha = false;
    let (pixels, _) = pixels.as_chunks_mut::<4>();
    for px in pixels {
        any_alpha |= px[3] != 0;
        px[0] = b;
        px[1] = g;
        px[2] = r;
    }
    any_alpha
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dwm::rgb;

    #[test]
    fn tint_keeps_alpha_and_replaces_colour() {
        let mut px = [0x10, 0x20, 0x30, 0x80, 0xF7, 0xC3, 0x4F, 0xFF, 0, 0, 0, 0];
        assert!(tint(&mut px, rgb(0xFC, 0xEA, 0x27)));
        assert_eq!(
            px,
            [
                0x27, 0xEA, 0xFC, 0x80, 0x27, 0xEA, 0xFC, 0xFF, 0x27, 0xEA, 0xFC, 0
            ]
        );
        let mut no_alpha = [1, 2, 3, 0, 4, 5, 6, 0];
        assert!(!tint(&mut no_alpha, 0));
    }
}
