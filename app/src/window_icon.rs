//! The settings window's icons, each from the layer of `icons/icon.ico` that
//! is drawn for its size. Tauri sets one image of the large size as the small
//! icon, which Windows then shrinks for the title bar.

use tauri::{Runtime, WebviewWindow, WindowEvent};
use windows::core::{Owned, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    LoadImageW, SendMessageW, HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON,
    SM_CXSMICON, WM_SETICON,
};

/// The id tauri-build gives the exe's icon.
const APP_ICON: u16 = 32512;

/// The icons a window shows now. Windows does not copy them, so keep this
/// until the window is gone or has other icons.
struct WindowIcons {
    _small: Owned<HICON>,
    _big: Owned<HICON>,
}

// SAFETY: an icon handle can be used and destroyed on any thread.
unsafe impl Send for WindowIcons {}

/// Gives `window` its icons, now and whenever its scaling changes. Call it on
/// the main thread. Without them the window keeps the icon Tauri set.
pub fn keep_sharp<R: Runtime>(window: &WebviewWindow<R>) {
    let hwnd = match window.hwnd() {
        Ok(h) => h.0 as isize,
        Err(e) => return log::warn!("no window for the icons: {e}"),
    };
    let set = move || match set_icons(HWND(hwnd as *mut _)) {
        Ok(icons) => Some(icons),
        Err(e) => {
            log::warn!("cannot set the window icons: {e}");
            None
        }
    };
    let shown = std::sync::Mutex::new(set());
    window.on_window_event(move |event| {
        if let WindowEvent::ScaleFactorChanged { .. } = event {
            if let Some(icons) = set() {
                // Drops the old icons, which the window no longer uses.
                *shown.lock().unwrap_or_else(|p| p.into_inner()) = Some(icons);
            }
        }
    });
}

/// Sets both icons of `hwnd` at the sizes for its scaling.
fn set_icons(hwnd: HWND) -> windows::core::Result<WindowIcons> {
    // SAFETY: a window that is gone gives 0.
    let (small, big) = icon_sizes(unsafe { GetDpiForWindow(hwnd) }.max(96));
    let icons = WindowIcons {
        _small: load_icon(small)?,
        _big: load_icon(big)?,
    };
    for (kind, icon) in [(ICON_SMALL, &icons._small), (ICON_BIG, &icons._big)] {
        // SAFETY: the caller keeps the icons for as long as the window has them.
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(kind as usize)),
                Some(LPARAM(icon.0 as isize)),
            )
        };
    }
    Ok(icons)
}

/// The width of the small (title bar) and large (taskbar, Alt+Tab) icon.
fn icon_sizes(dpi: u32) -> (i32, i32) {
    // SAFETY: only reads system settings.
    unsafe {
        (
            GetSystemMetricsForDpi(SM_CXSMICON, dpi),
            GetSystemMetricsForDpi(SM_CXICON, dpi),
        )
    }
}

/// The exe's icon at `size` pixels: the layer of that size, or the nearest
/// one scaled by Windows.
fn load_icon(size: i32) -> windows::core::Result<Owned<HICON>> {
    // SAFETY: a numeric resource id takes the place of the name, and the new
    // icon is not shared, so this owns it.
    unsafe {
        let icon = LoadImageW(
            Some(GetModuleHandleW(None)?.into()),
            PCWSTR(APP_ICON as usize as *const u16),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        )?;
        Ok(Owned::new(HICON(icon.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    use windows::Win32::Graphics::Gdi::{
        DeleteObject, GetDC, GetDIBits, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetIconInfo, ICONINFO, WINDOW_EX_STYLE, WM_GETICON,
        WS_OVERLAPPED,
    };

    const ICO: &[u8] = include_bytes!("../icons/icon.ico");

    /// The BGRA pixels, bottom row first, of the ICO layer of `size` pixels.
    fn layer(size: i32) -> Vec<u8> {
        let count = u16::from_le_bytes([ICO[4], ICO[5]]) as usize;
        let entry = (0..count)
            .map(|i| &ICO[6 + 16 * i..][..16])
            .find(|e| e[0] as i32 == size)
            .unwrap_or_else(|| panic!("no layer of {size} px"));
        let at = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        // A bitmap layer: a 40 byte header, then the pixels.
        ICO[at + 40..][..(size * size * 4) as usize].to_vec()
    }

    /// The same for an icon that is `size` pixels wide.
    fn pixels(icon: HICON, size: i32) -> Vec<u8> {
        let mut info = ICONINFO::default();
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: `out` holds size x size pixels of 4 bytes, checked against
        // the bitmap before it is filled.
        unsafe {
            GetIconInfo(icon, &mut info).unwrap();
            let dc = GetDC(None);
            GetDIBits(dc, info.hbmColor, 0, 0, None, &mut bmi, DIB_RGB_COLORS);
            assert_eq!(
                (bmi.bmiHeader.biWidth, bmi.bmiHeader.biHeight),
                (size, size)
            );
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = 0;
            let mut out = vec![0u8; (size * size * 4) as usize];
            let rows = GetDIBits(
                dc,
                info.hbmColor,
                0,
                size as u32,
                Some(out.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            assert_eq!(rows, size);
            ReleaseDC(None, dc);
            let _ = DeleteObject(info.hbmColor.into());
            let _ = DeleteObject(info.hbmMask.into());
            out
        }
    }

    #[test]
    fn sizes_follow_the_scaling() {
        assert_eq!(icon_sizes(96), (16, 32));
        assert_eq!(icon_sizes(120), (20, 40));
        assert_eq!(icon_sizes(144), (24, 48));
        assert_eq!(icon_sizes(192), (32, 64));
    }

    #[test]
    fn each_size_is_its_own_layer() {
        for size in [16, 20, 24, 32, 40, 48, 64] {
            let icon = load_icon(size).unwrap();
            assert!(pixels(*icon, size) == layer(size), "{size} px");
        }
    }

    #[test]
    fn a_window_gets_both_icons() {
        // SAFETY: the window lives and dies in this test, on this thread.
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("icons"),
                WS_OVERLAPPED,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let (small, big) = icon_sizes(GetDpiForWindow(hwnd));
            let icons = set_icons(hwnd).unwrap();
            for (kind, size) in [(ICON_SMALL, small), (ICON_BIG, big)] {
                let icon = SendMessageW(hwnd, WM_GETICON, Some(WPARAM(kind as usize)), None);
                let icon = HICON(icon.0 as *mut _);
                assert!(pixels(icon, size) == layer(size), "{size} px");
            }
            DestroyWindow(hwnd).unwrap();
            drop(icons);
        }
    }
}
