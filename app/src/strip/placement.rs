//! Where the strip goes on the taskbar: next to the tray or at the left
//! edge, never over the app buttons.
//!
//! [`read`] reads the live taskbar with plain Win32 calls. The app button
//! edge comes from UI Automation on a separate worker thread
//! (`strip::uia`) and is passed in. [`limits`], [`compute`],
//! [`available_px`], [`is_hidden`] and [`same_row`] are pure so they can be
//! tested.

use serde::{Deserialize, Serialize};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetAncestor, GetWindowRect, GetWindowThreadProcessId,
    IsWindowVisible, WindowFromPoint, GA_ROOT,
};

use crate::strip::layout::is_vertical;

/// Gap between the strip and the tray, or the left edge, in DIPs.
pub const EDGE_GAP_DIP: f32 = 2.0;
/// Gap between the app buttons and the strip, in DIPs.
pub const APP_GAP_DIP: f32 = crate::strip::layout::MIN_APP_GAP_DIP;
/// A window ending this close to the tray, or to the next widget, leaves no
/// gap worth using.
pub const NEIGHBOUR_GAP_DIP: f32 = 16.0;
/// With less room than this left of Start, the strip goes next to the tray.
const MIN_LEFT_DIP: f32 = 32.0;
/// A taskbar with less than this many pixels on its monitor is auto-hidden.
const HIDDEN_THRESHOLD_PX: i32 = 4;

/// `r` with x and y swapped for a vertical taskbar. All placement works along
/// the taskbar, so its rules hold on every edge: "left" is up and "right" is
/// down on a vertical one. Doing it twice gives `r` back.
pub fn along(r: &RECT, vertical: bool) -> RECT {
    if !vertical {
        return *r;
    }
    RECT {
        left: r.top,
        top: r.left,
        right: r.bottom,
        bottom: r.right,
    }
}

/// The taskbar as last read. Its positions are [`along`] it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TaskbarInfo {
    /// On the left or right edge of the screen.
    pub vertical: bool,
    /// Taskbar window rect in screen pixels.
    pub taskbar: RECT,
    /// Left edge of the tray in screen pixels.
    pub tray_left: i32,
    /// Rightmost edge of app buttons, Start, Search and Widgets, in screen pixels.
    pub buttons_right: i32,
    /// Left edge of the Start button in screen pixels, once found.
    pub start_left: Option<i32>,
    pub dpi: u32,
    /// Auto-hide has slid the taskbar off screen.
    pub hidden: bool,
    /// A full-screen app is in front of it, see [`covers`].
    pub covered: bool,
}

impl TaskbarInfo {
    pub fn scale(&self) -> f32 {
        self.dpi.max(1) as f32 / 96.0
    }

    /// How thick the taskbar is, in pixels.
    pub fn height(&self) -> i32 {
        self.taskbar.bottom - self.taskbar.top
    }

    /// The taskbar window on screen.
    pub fn screen_rect(&self) -> RECT {
        along(&self.taskbar, self.vertical)
    }

    /// The width of a vertical taskbar in DIPs.
    pub fn column_dip(&self) -> Option<f32> {
        self.vertical.then(|| self.height() as f32 / self.scale())
    }

    /// Takes over a finished button search, unless the taskbar has turned
    /// since. Capped at the tray edge.
    pub fn set_buttons(&mut self, buttons: &Buttons) {
        if buttons.vertical != self.vertical {
            return;
        }
        self.buttons_right = buttons.right.min(self.tray_left);
        self.start_left = buttons.start_left;
    }
}

/// The taskbar's buttons, as UI Automation reports them, in screen pixels
/// [`along`] the taskbar.
#[derive(Debug, Clone, PartialEq)]
pub struct Buttons {
    /// Measured on a vertical taskbar.
    pub vertical: bool,
    /// Rightmost edge of any button.
    pub right: i32,
    /// Left edge of Start.
    pub start_left: Option<i32>,
    /// Buttons that end left of Start, such as the weather button.
    pub before_start: Vec<RECT>,
}

/// The end of the taskbar the strip sits at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Side {
    /// Next to the tray.
    #[default]
    Tray,
    /// At the left edge of the taskbar (the top of a vertical one), before
    /// Start.
    Left,
}

/// Where the user wants the strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Place {
    pub side: Side,
    /// Extra room to leave at that end, in DIPs.
    pub offset: u32,
}

fn scaled(dip: f32, scale: f32) -> i32 {
    (dip * scale).round() as i32
}

/// The room the strip may use, in screen pixels, before the gaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub left: i32,
    pub right: i32,
    /// The limit the strip sits against.
    pub side: Side,
}

/// True for a window the size of a taskbar widget: not empty, in the
/// taskbar's row, and at most half as wide. Anything wider is a background
/// or an overlay.
pub fn is_neighbour(rect: &RECT, taskbar: &RECT) -> bool {
    let w = rect.right - rect.left;
    w > 0
        && w <= (taskbar.right - taskbar.left) / 2
        && rect.top < rect.bottom
        && rect.top < taskbar.bottom
        && rect.bottom > taskbar.top
}

/// The gap on the taskbar to put the strip in, less the user's offset at its
/// end. `blocks` are the things to stay clear of: other apps' widgets and the
/// buttons before Start. On the left side the room ends at Start; without
/// Start, or with next to no room there, the strip goes next to the tray,
/// where the offset for the left side does not count.
pub fn limits(info: &TaskbarInfo, blocks: &[RECT], place: Place, needed_px: i32) -> Limits {
    let mut offset = scaled(place.offset as f32, info.scale());
    if let (Side::Left, Some(start)) = (place.side, info.start_left) {
        // Mirrored, so the edge plays the part of the tray.
        let mirrored = blocks.iter().map(|b| (-b.right, -b.left)).collect();
        let edge = -info.taskbar.left;
        let (l, r) = pick_gap(info, (-start, edge), mirrored, offset, needed_px);
        let limits = Limits {
            left: -r,
            right: -l,
            side: Side::Left,
        };
        if available_px(info, &limits) >= scaled(MIN_LEFT_DIP, info.scale()) {
            return limits;
        }
    }
    if place.side == Side::Left {
        offset = 0;
    }
    let spans = blocks.iter().map(|b| (b.left, b.right)).collect();
    let room = (info.buttons_right, info.tray_left);
    let (left, right) = pick_gap(info, room, spans, offset, needed_px);
    Limits {
        left,
        right,
        side: Side::Tray,
    }
}

/// Splits `room` into the gaps `blocks` leave and takes `offset` off the end
/// of each. The last gap that holds `needed_px` of strip wins, or the widest
/// when none does. Anything narrower than `NEIGHBOUR_GAP_DIP` between two
/// blocks, or at the end, is no gap. All spans are (start, end).
fn pick_gap(
    info: &TaskbarInfo,
    room: (i32, i32),
    mut blocks: Vec<(i32, i32)>,
    offset: i32,
    needed_px: i32,
) -> (i32, i32) {
    let near = scaled(NEIGHBOUR_GAP_DIP, info.scale());
    let gap = |start: i32, end: i32| (start.max(room.0), end - offset);
    blocks.sort_unstable_by_key(|b| -b.1);
    let mut gaps = Vec::new();
    let mut end = room.1;
    for b in blocks.iter().filter(|b| b.0 < room.1) {
        if b.1 < end - near {
            gaps.push(gap(b.1, end));
        }
        end = end.min(b.0);
    }
    let last = gap(room.0, end);
    gaps.push(last);
    let needed = needed_px.max(1) + margins(info);
    let fits = gaps.iter().find(|g| g.1 - g.0 >= needed);
    // `rev` because `max_by_key` keeps the last of equals: nearest the end.
    let widest = || gaps.iter().rev().max_by_key(|g| g.1 - g.0);
    fits.or_else(widest).copied().unwrap_or(last)
}

/// Pixels to leave free at both ends of the strip together.
fn margins(info: &TaskbarInfo) -> i32 {
    scaled(APP_GAP_DIP, info.scale()) + scaled(EDGE_GAP_DIP, info.scale())
}

/// The strip rect relative to the taskbar (x, y, w, h), `EDGE_GAP_DIP` from
/// the limit on its side, for a strip `length_px` long. `None` while the
/// taskbar is auto-hidden.
pub fn compute(
    info: &TaskbarInfo,
    limits: &Limits,
    length_px: i32,
) -> Option<(i32, i32, i32, i32)> {
    if info.hidden {
        return None;
    }
    let gap = scaled(EDGE_GAP_DIP, info.scale());
    let length = length_px.max(0);
    let start = match limits.side {
        Side::Tray => limits.right - gap - length,
        Side::Left => limits.left + gap,
    };
    let start = (start - info.taskbar.left).max(0);
    Some(if info.vertical {
        (0, start, info.height(), length)
    } else {
        (start, 0, length, info.height())
    })
}

/// Pixels the strip may use between the limits.
pub fn available_px(info: &TaskbarInfo, limits: &Limits) -> i32 {
    (limits.right - limits.left - margins(info)).max(0)
}

/// True when less than `HIDDEN_THRESHOLD_PX` of the taskbar is on its monitor
/// in the taskbar's thin direction.
pub fn is_hidden(taskbar: &RECT, monitor: &RECT) -> bool {
    let w = taskbar.right.min(monitor.right) - taskbar.left.max(monitor.left);
    let h = taskbar.bottom.min(monitor.bottom) - taskbar.top.max(monitor.top);
    w.min(h) < HIDDEN_THRESHOLD_PX
}

/// True when a window in front of the taskbar fills its whole screen, so the
/// taskbar is not there to see. A maximized window leaves the taskbar free, and
/// the small windows of the taskbar itself and of other apps cover only a part.
pub fn covers(window: &RECT, monitor: &RECT) -> bool {
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

/// True when two readings share the taskbar row: same direction, extent along
/// it, tray edge and DPI. Auto-hide only moves the taskbar across its row, so
/// the app button edge measured for one still holds for the other.
pub fn same_row(a: &TaskbarInfo, b: &TaskbarInfo) -> bool {
    a.vertical == b.vertical
        && a.taskbar.left == b.taskbar.left
        && a.taskbar.right == b.taskbar.right
        && a.tray_left == b.tray_left
        && a.dpi == b.dpi
}

/// True when the taskbar went to another edge of the screen between two
/// readings. Auto-hide moves it by less than its own thickness.
pub fn changed_edge(a: &TaskbarInfo, b: &TaskbarInfo) -> bool {
    a.vertical != b.vertical || (a.taskbar.top - b.taskbar.top).abs() > a.height()
}

/// Conservative guess when no UI Automation result is available yet:
/// center plus a quarter width.
pub fn fallback_buttons_right(taskbar: &RECT) -> i32 {
    let width = taskbar.right - taskbar.left;
    taskbar.left + width / 2 + width / 4
}

/// The taskbar window, if Explorer is running.
pub fn taskbar_hwnd() -> Option<HWND> {
    // SAFETY: plain window lookup.
    unsafe { FindWindowW(w!("Shell_TrayWnd"), None) }
        .ok()
        .filter(|h| !h.is_invalid())
}

/// The tray window, a child of the taskbar.
pub fn tray_hwnd(taskbar: HWND) -> Option<HWND> {
    // SAFETY: plain window lookup.
    unsafe { FindWindowExW(Some(taskbar), None, w!("TrayNotifyWnd"), None) }
        .ok()
        .filter(|h| !h.is_invalid())
}

/// The process that owns a window; 0 when the window is gone.
pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: valid out pointer; a stale handle leaves `pid` at 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Visible direct children of the taskbar with their process ids. Local
/// calls only: never waits on the owners.
pub fn visible_children(taskbar: HWND) -> Vec<(HWND, u32)> {
    let mut out = Vec::new();
    let mut after: Option<HWND> = None;
    // SAFETY: plain window enumeration; a handle that goes stale only makes
    // the later calls fail.
    unsafe {
        while let Ok(child) = FindWindowExW(Some(taskbar), after, PCWSTR::null(), PCWSTR::null()) {
            if child.is_invalid() {
                break;
            }
            after = Some(child);
            if IsWindowVisible(child).as_bool() {
                out.push((child, window_pid(child)));
            }
        }
    }
    out
}

/// Another app's widget on the taskbar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Neighbour {
    pub pid: u32,
    /// In screen pixels, [`along`] the taskbar.
    pub rect: RECT,
}

/// True for a process that is neither Perchbar nor Explorer.
pub fn is_foreign(pid: u32, own_pid: u32, explorer_pid: u32) -> bool {
    pid != 0 && pid != own_pid && pid != explorer_pid
}

/// Other apps' widgets on the taskbar now.
pub fn neighbours(taskbar: HWND, info: &TaskbarInfo) -> Vec<Neighbour> {
    let own = std::process::id();
    let explorer = window_pid(taskbar);
    if explorer == 0 {
        return Vec::new();
    }
    visible_children(taskbar)
        .into_iter()
        .filter(|&(_, pid)| is_foreign(pid, own, explorer))
        .filter_map(|(child, pid)| {
            let mut rect = RECT::default();
            // SAFETY: valid out pointer; a vanished window gives an error.
            unsafe { GetWindowRect(child, &mut rect) }.ok()?;
            let rect = along(&rect, info.vertical);
            is_neighbour(&rect, &info.taskbar).then_some(Neighbour { pid, rect })
        })
        .collect()
}

/// Reads the live taskbar with Win32 calls only (no cross-process COM).
/// `buttons` is the last UI Automation result for this taskbar, or `None` to
/// use [`fallback_buttons_right`].
pub fn read(taskbar: HWND, buttons: Option<&Buttons>) -> Option<TaskbarInfo> {
    let mut tb = RECT::default();
    // SAFETY: valid out pointer; the window may vanish, which gives an error.
    unsafe { GetWindowRect(taskbar, &mut tb) }.ok()?;
    let monitor = monitor_rect(taskbar);
    let hidden = monitor.is_some_and(|m| is_hidden(&tb, &m));
    let covered = monitor.is_some_and(|m| !hidden && is_covered(taskbar, &tb, &m));
    let vertical = is_vertical(&tb);
    let tb = along(&tb, vertical);
    let tray_left = tray_hwnd(taskbar)
        .and_then(|tray| {
            let mut r = RECT::default();
            // SAFETY: valid out pointer.
            unsafe { GetWindowRect(tray, &mut r) }.ok()?;
            Some(along(&r, vertical).left)
        })
        .unwrap_or(tb.right);
    // SAFETY: plain call on a window handle.
    let dpi = unsafe { GetDpiForWindow(taskbar) }.max(96);
    let mut info = TaskbarInfo {
        vertical,
        taskbar: tb,
        tray_left,
        buttons_right: fallback_buttons_right(&tb).min(tray_left),
        start_left: None,
        dpi,
        hidden,
        covered,
    };
    if let Some(b) = buttons {
        info.set_buttons(b);
    }
    Some(info)
}

/// The top-level window that someone sees in the middle of the taskbar.
fn in_front(taskbar: &RECT) -> Option<HWND> {
    let middle = POINT {
        x: (taskbar.left + taskbar.right) / 2,
        y: (taskbar.top + taskbar.bottom) / 2,
    };
    // SAFETY: plain window lookups; they do not ask the owner of the window.
    let root = unsafe { GetAncestor(WindowFromPoint(middle), GA_ROOT) };
    (!root.is_invalid()).then_some(root)
}

/// Whether a full-screen app is in front of the taskbar at `rect`.
fn is_covered(taskbar: HWND, rect: &RECT, monitor: &RECT) -> bool {
    in_front(rect).is_some_and(|front| {
        let mut r = RECT::default();
        // SAFETY: valid out pointer; a vanished window gives an error.
        front != taskbar && unsafe { GetWindowRect(front, &mut r) }.is_ok() && covers(&r, monitor)
    })
}

fn monitor_rect(taskbar: HWND) -> Option<RECT> {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `mi` is a valid MONITORINFO with cbSize set.
    unsafe {
        let mon = MonitorFromWindow(taskbar, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(mon, &mut mi)
            .as_bool()
            .then_some(mi.rcMonitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(tray_left: i32, buttons_right: i32, dpi: u32, hidden: bool) -> TaskbarInfo {
        TaskbarInfo {
            vertical: false,
            taskbar: RECT {
                left: 0,
                top: 1032,
                right: 1920,
                bottom: 1080,
            },
            tray_left,
            buttons_right,
            start_left: None,
            dpi,
            hidden,
            covered: false,
        }
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    /// A window in the taskbar's row.
    fn row(left: i32, right: i32) -> RECT {
        rect(left, 1032, right, 1080)
    }

    fn tray(offset: u32) -> Place {
        Place {
            side: Side::Tray,
            offset,
        }
    }

    fn left(offset: u32) -> Place {
        Place {
            side: Side::Left,
            offset,
        }
    }

    /// Centred apps: Start at 800, the last app ends at 1100, tray at 1700.
    fn centred() -> TaskbarInfo {
        TaskbarInfo {
            start_left: Some(800),
            ..info(1700, 1100, 96, false)
        }
    }

    /// The left and right limit and where a 200 pixel strip starts.
    fn placed(i: &TaskbarInfo, blocks: &[RECT], place: Place) -> (i32, i32, i32) {
        let l = limits(i, blocks, place, 200);
        (l.left, l.right, compute(i, &l, 200).unwrap().0)
    }

    #[test]
    fn only_a_window_over_the_whole_screen_covers_the_taskbar() {
        let rect = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        // The second screen, left of the main one.
        for dx in [0, -2880] {
            let at = |l, t, r, b| rect(l + dx, t, r + dx, b);
            let screen = at(0, 0, 2880, 1800);
            // Full screen, also with a border outside the screen or over two screens.
            assert!(covers(&screen, &screen));
            assert!(covers(&at(-8, -8, 2888, 1808), &screen));
            assert!(covers(&at(0, 0, 5760, 1800), &screen));
            // Maximized, a part of the screen, and an app on the other screen.
            assert!(!covers(&at(-8, -8, 2888, 1760), &screen));
            assert!(!covers(&at(0, 1700, 2880, 1800), &screen));
            assert!(!covers(&at(0, 0, 1440, 1800), &screen));
            assert!(!covers(&at(2880, 0, 5760, 1800), &screen));
        }
    }

    #[test]
    fn left_side_starts_at_the_edge_and_ends_at_start() {
        let i = centred();
        assert_eq!(placed(&i, &[], left(0)), (0, 800, 2));
        assert_eq!(available_px(&i, &limits(&i, &[], left(0), 200)), 790);
        assert_eq!(placed(&i, &[], left(100)), (100, 800, 102));
    }

    #[test]
    fn left_side_works_on_a_taskbar_that_does_not_start_at_zero() {
        let mut i = centred();
        i.taskbar.left = -1920;
        i.taskbar.right = 0;
        i.start_left = Some(-1120);
        assert_eq!(placed(&i, &[], left(0)), (-1920, -1120, 2));
    }

    #[test]
    fn left_side_keeps_clear_of_the_weather_button_and_widgets() {
        let i = centred();
        assert_eq!(placed(&i, &[row(0, 150)], left(0)), (150, 800, 152));
        let blocks = [row(160, 300), row(0, 150)];
        assert_eq!(placed(&i, &blocks, left(0)), (300, 800, 302));
        // Too narrow before the widget, room after it.
        assert_eq!(placed(&i, &[row(100, 300)], left(0)), (300, 800, 302));
        assert_eq!(placed(&i, &[row(400, 500)], left(0)), (0, 400, 2));
    }

    #[test]
    fn left_side_folds_instead_of_changing_sides() {
        let mut i = centred();
        i.start_left = Some(150);
        assert_eq!(placed(&i, &[], left(0)).0, 0);
    }

    #[test]
    fn left_side_without_room_or_start_falls_back_to_the_tray() {
        let mut i = centred();
        for start in [None, Some(0), Some(12)] {
            i.start_left = start;
            assert_eq!(placed(&i, &[], left(0)), placed(&i, &[], tray(0)));
        }
    }

    /// This laptop's taskbar on the right edge of the screen, at 150%.
    fn on_the_right() -> TaskbarInfo {
        let bar = rect(2808, 0, 2880, 1800);
        let vertical = is_vertical(&bar);
        TaskbarInfo {
            vertical,
            taskbar: along(&bar, vertical),
            tray_left: along(&rect(2808, 1542, 2880, 1800), vertical).left,
            buttons_right: along(&rect(2808, 1045, 2880, 1093), vertical).right,
            start_left: Some(along(&rect(2808, 707, 2880, 757), vertical).left),
            dpi: 144,
            hidden: false,
            covered: false,
        }
    }

    #[test]
    fn a_vertical_strip_sits_above_the_tray_or_at_the_top() {
        let i = on_the_right();
        assert_eq!(i.column_dip(), Some(48.0));
        assert_eq!(i.screen_rect(), rect(2808, 0, 2880, 1800));
        let l = limits(&i, &[], tray(0), 200);
        assert_eq!((l.left, l.right), (1093, 1542));
        assert_eq!(compute(&i, &l, 200), Some((0, 1339, 72, 200)));
        let l = limits(&i, &[], left(0), 200);
        assert_eq!((l.left, l.right), (0, 707));
        assert_eq!(compute(&i, &l, 200), Some((0, 3, 72, 200)));
    }

    #[test]
    fn a_vertical_strip_keeps_clear_of_a_widget_above_the_tray() {
        let i = on_the_right();
        let widget = along(&rect(2808, 1400, 2880, 1540), i.vertical);
        assert!(is_neighbour(&widget, &i.taskbar));
        let l = limits(&i, &[widget], tray(0), 200);
        assert_eq!(compute(&i, &l, 200), Some((0, 1197, 72, 200)));
    }

    #[test]
    fn buttons_measured_before_the_taskbar_turned_are_ignored() {
        let mut i = on_the_right();
        let old = Buttons {
            vertical: false,
            right: 1598,
            start_left: Some(1281),
            before_start: Vec::new(),
        };
        i.set_buttons(&old);
        assert_eq!((i.buttons_right, i.start_left), (1093, Some(707)));
        let mut turned = i;
        turned.vertical = false;
        assert!(!same_row(&i, &turned));
    }

    #[test]
    fn the_left_offset_does_not_shrink_the_room_next_to_the_tray() {
        let mut i = info(1700, 1470, 96, false);
        i.start_left = Some(430);
        // 400 of the 430 on the left are kept free: too little is left.
        assert_eq!(placed(&i, &[], left(400)), placed(&i, &[], tray(0)));
    }

    #[test]
    fn left_side_at_150_percent_on_a_monitor_left_of_the_primary_one() {
        let mut i = info(-300, -700, 144, false);
        i.taskbar.left = -1920;
        i.taskbar.right = 0;
        i.start_left = Some(-1120);
        // A widget at the edge, then 10 DIPs of extra space.
        assert_eq!(placed(&i, &[row(-1920, -1800)], left(10)).0, -1785);
        // A widget over Start ends the room; one beyond it does not matter.
        assert_eq!(placed(&i, &[row(-1200, -1000)], left(0)).1, -1200);
        assert_eq!(placed(&i, &[row(-1000, -900)], left(0)).1, -1120);
    }

    #[test]
    fn a_move_to_another_edge_is_not_an_auto_hide() {
        let right = on_the_right();
        let at = |bar: RECT| TaskbarInfo {
            vertical: is_vertical(&bar),
            taskbar: along(&bar, is_vertical(&bar)),
            ..right
        };
        assert!(changed_edge(&right, &at(rect(0, 0, 72, 1800))));
        assert!(changed_edge(&right, &at(rect(0, 1728, 2880, 1800))));
        assert!(!changed_edge(&right, &at(rect(2878, 0, 2950, 1800))));
    }

    /// The limits with no neighbours and no offset.
    fn free(i: &TaskbarInfo) -> Limits {
        limits(i, &[], tray(0), 0)
    }

    #[test]
    fn strip_sits_left_of_tray() {
        let i = info(1700, 1100, 96, false);
        assert_eq!(compute(&i, &free(&i), 200), Some((1498, 0, 200, 48)));
    }

    #[test]
    fn neighbour_at_the_tray_moves_the_right_limit() {
        let i = info(1700, 1100, 96, false);
        let l = limits(&i, &[row(1500, 1698)], tray(0), 200);
        assert_eq!((l.left, l.right), (1100, 1500));
        assert_eq!(compute(&i, &l, 200), Some((1298, 0, 200, 48)));
        assert_eq!(available_px(&i, &l), 390);
    }

    #[test]
    fn neighbours_in_a_row_chain_in_any_order() {
        let i = info(1700, 1100, 96, false);
        let (near, far) = (row(1500, 1698), row(1400, 1498));
        assert_eq!(limits(&i, &[near, far], tray(0), 200).right, 1400);
        assert_eq!(limits(&i, &[far, near], tray(0), 200).right, 1400);
    }

    #[test]
    fn neighbour_overlapping_the_tray_edge_counts() {
        let i = info(1700, 1100, 96, false);
        assert_eq!(limits(&i, &[row(1600, 1750)], tray(0), 200).right, 1600);
    }

    #[test]
    fn detached_neighbour_raises_the_left_limit() {
        let i = info(1700, 1100, 96, false);
        let l = limits(&i, &[row(1200, 1400)], tray(0), 200);
        assert_eq!((l.left, l.right), (1400, 1700));
    }

    #[test]
    fn strip_goes_past_a_neighbour_when_the_gap_is_too_narrow() {
        // 205 pixels beside the tray hold 195 of strip.
        let i = info(1700, 1100, 96, false);
        let n = [row(1400, 1495)];
        let l = limits(&i, &n, tray(0), 195);
        assert_eq!((l.left, l.right), (1495, 1700));
        let l = limits(&i, &n, tray(0), 196);
        assert_eq!((l.left, l.right), (1100, 1400));
    }

    #[test]
    fn strip_that_fits_nowhere_gets_the_widest_gap() {
        let i = info(1700, 1100, 96, false);
        let l = limits(&i, &[row(1300, 1400)], tray(0), 900);
        assert_eq!((l.left, l.right), (1400, 1700));
        let l = limits(&i, &[row(1500, 1600)], tray(0), 900);
        assert_eq!((l.left, l.right), (1100, 1500));
    }

    #[test]
    fn offset_moves_the_strip_past_a_detached_neighbour() {
        let i = info(1700, 1100, 96, false);
        let l = limits(&i, &[row(1400, 1500)], tray(0), 180);
        assert_eq!((l.left, l.right), (1500, 1700));
        let l = limits(&i, &[row(1400, 1500)], tray(50), 180);
        assert_eq!((l.left, l.right), (1100, 1350));
    }

    #[test]
    fn neighbour_left_of_the_buttons_changes_nothing() {
        let i = info(1700, 1100, 96, false);
        assert_eq!(limits(&i, &[row(0, 300)], tray(0), 200), free(&i));
    }

    #[test]
    fn neighbour_distance_scales_with_dpi() {
        // 16 DIP is 24 pixels at 150%.
        let i = info(1700, 1100, 144, false);
        assert_eq!(limits(&i, &[row(1500, 1676)], tray(0), 0).right, 1500);
        assert_eq!(limits(&i, &[row(1500, 1675)], tray(0), 0).right, 1700);
    }

    #[test]
    fn offset_scales_and_applies_after_neighbours() {
        let i = info(1700, 1100, 96, false);
        assert_eq!(limits(&i, &[row(1500, 1698)], tray(100), 200).right, 1400);
        let i = info(1700, 1100, 144, false);
        assert_eq!(limits(&i, &[], tray(100), 200).right, 1550);
    }

    #[test]
    fn offset_beyond_the_free_space_leaves_nothing() {
        let i = info(1700, 1100, 96, false);
        assert_eq!(available_px(&i, &limits(&i, &[], tray(2000), 200)), 0);
    }

    #[test]
    fn foreign_means_neither_ours_nor_explorers() {
        assert!(is_foreign(30, 10, 20));
        assert!(!is_foreign(10, 10, 20));
        assert!(!is_foreign(20, 10, 20));
        assert!(!is_foreign(0, 10, 20));
    }

    #[test]
    fn only_widget_sized_windows_are_neighbours() {
        let tb = rect(0, 1032, 1920, 1080);
        assert!(is_neighbour(&row(1500, 1698), &tb));
        assert!(is_neighbour(&row(0, 960), &tb));
        assert!(!is_neighbour(&row(0, 961), &tb));
        assert!(!is_neighbour(&row(0, 1920), &tb));
        assert!(!is_neighbour(&row(1500, 1500), &tb));
        assert!(!is_neighbour(&rect(1500, 900, 1698, 1000), &tb));
    }

    #[test]
    fn available_excludes_buttons_and_gap() {
        let i = info(1700, 1100, 96, false);
        assert_eq!(available_px(&i, &free(&i)), 590);
    }

    #[test]
    fn available_never_negative() {
        for buttons_right in [1695, 1900] {
            let i = info(1700, buttons_right, 96, false);
            assert_eq!(available_px(&i, &free(&i)), 0);
        }
    }

    #[test]
    fn hidden_taskbar_gives_none() {
        let i = info(1700, 1100, 96, true);
        assert_eq!(compute(&i, &free(&i), 200), None);
    }

    #[test]
    fn scales_gap_with_dpi() {
        let i = info(1700, 1100, 144, false);
        // Right edge gap round(2 * 1.5) = 3; app gap round(8 * 1.5) = 12.
        let l = free(&i);
        assert_eq!(compute(&i, &l, 200), Some((1700 - 3 - 200, 0, 200, 48)));
        assert_eq!(available_px(&i, &l), 1700 - 1100 - 12 - 3);
    }

    #[test]
    fn auto_hidden_when_under_four_pixels_on_monitor() {
        let mon = rect(0, 0, 1920, 1080);
        assert!(!is_hidden(&rect(0, 1032, 1920, 1080), &mon));
        assert!(is_hidden(&rect(0, 1078, 1920, 1126), &mon));
        assert!(!is_hidden(&rect(0, 1076, 1920, 1124), &mon));
        // A taskbar on a second monitor is judged against that monitor.
        let right = rect(1920, 0, 3840, 1080);
        assert!(!is_hidden(&rect(1920, 1032, 3840, 1080), &right));
    }

    #[test]
    fn button_edge_is_reused_only_for_the_same_row() {
        let prev = info(1700, 1100, 96, false);
        assert!(same_row(&prev, &prev));
        // Auto-hide slides the taskbar down; the row is the same.
        let slid = TaskbarInfo {
            taskbar: rect(0, 1078, 1920, 1126),
            hidden: true,
            ..prev
        };
        assert!(same_row(&prev, &slid));
        assert!(!same_row(&prev, &info(1650, 1100, 96, false)));
        assert!(!same_row(&prev, &info(1700, 1100, 144, false)));
        let wider = TaskbarInfo {
            taskbar: rect(0, 1032, 2560, 1080),
            ..prev
        };
        assert!(!same_row(&prev, &wider));
    }

    #[test]
    fn fallback_guess_is_right_of_center() {
        assert_eq!(fallback_buttons_right(&rect(0, 1032, 1920, 1080)), 1440);
    }
}
