//! Keeps the settings page as large as its window when the text size of
//! Windows changes. The title bar then grows or shrinks, and with it the room
//! for the page, but Windows sends no `WM_SIZE` for that. Without it the bottom
//! of the page stays below the window, or a strip under the page stays empty.

use tauri::{Runtime, WebviewWindow};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, IsIconic, IsZoomed, SendMessageW, SIZE_MAXIMIZED, SIZE_RESTORED, WM_NCDESTROY,
    WM_SETTINGCHANGE, WM_SIZE,
};

/// Tells this subclass apart from those of Tauri and WebView2.
const SUBCLASS: usize = 0x50657263;

/// Call it on the main thread, which the window belongs to.
pub fn follow_title_bar<R: Runtime>(window: &WebviewWindow<R>) {
    match window.hwnd() {
        Ok(hwnd) => follow(HWND(hwnd.0)),
        Err(e) => log::warn!("no window to keep the page in size: {e}"),
    }
}

fn follow(hwnd: HWND) {
    // SAFETY: `on_message` needs no data and removes itself with the window.
    if !unsafe { SetWindowSubclass(hwnd, Some(on_message), SUBCLASS, 0) }.as_bool() {
        log::warn!("cannot keep the page in size when the text size changes");
    }
}

/// Tells the window its own size again. Windows sends `WM_SETTINGCHANGE` after
/// the title bar has its new height, whatever setting it was.
unsafe extern "system" fn on_message(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: called by Windows, on the thread of this window.
    unsafe {
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(on_message), SUBCLASS);
        }
        let result = DefSubclassProc(hwnd, msg, wparam, lparam);
        let mut room = RECT::default();
        // A minimized window has no room. It gets a WM_SIZE when it comes back.
        if msg == WM_SETTINGCHANGE
            && !IsIconic(hwnd).as_bool()
            && GetClientRect(hwnd, &mut room).is_ok()
        {
            let kind = match IsZoomed(hwnd).as_bool() {
                true => SIZE_MAXIMIZED,
                false => SIZE_RESTORED,
            };
            let size = (room.right & 0xffff) | (room.bottom << 16);
            SendMessageW(
                hwnd,
                WM_SIZE,
                Some(WPARAM(kind as usize)),
                Some(LPARAM(size as isize)),
            );
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, ShowWindow, SW_SHOWMINNOACTIVE, WINDOW_EX_STYLE,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
    };

    thread_local! {
        static SIZES: RefCell<Vec<(usize, i32, i32)>> = const { RefCell::new(Vec::new()) };
    }

    unsafe extern "system" fn note_sizes(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_SIZE {
            let (w, h) = (lparam.0 & 0xffff, (lparam.0 >> 16) & 0xffff);
            SIZES.with_borrow_mut(|s| s.push((wparam.0, w as i32, h as i32)));
        }
        // SAFETY: called by Windows.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    #[test]
    fn a_changed_setting_tells_the_window_its_size() {
        // SAFETY: the window lives and dies in this test, on this thread.
        unsafe {
            let style = WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0);
            let (class, name) = (w!("STATIC"), w!("size"));
            let hwnd = CreateWindowExW(
                style,
                class,
                name,
                WS_OVERLAPPEDWINDOW,
                -3000,
                -3000,
                640,
                480,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            assert!(SetWindowSubclass(hwnd, Some(note_sizes), 1, 0).as_bool());
            follow(hwnd);
            let mut room = RECT::default();
            GetClientRect(hwnd, &mut room).unwrap();
            let changed = || {
                SIZES.take();
                SendMessageW(hwnd, WM_SETTINGCHANGE, None, None);
                SIZES.take()
            };
            assert_eq!(changed(), [(0, room.right, room.bottom)]);

            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            assert_eq!(changed(), [], "minimized");
            DestroyWindow(hwnd).unwrap();
        }
    }
}
