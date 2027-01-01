//! The strip window: a per-pixel-alpha layered child of `Shell_TrayWnd`.
//!
//! Everything runs on one thread with a Win32 message loop. A hidden
//! top-level control window owns the timers and receives broadcasts
//! (`TaskbarCreated`, `WM_SETTINGCHANGE`) that a taskbar child would not.
//! State lives in a thread-local and is only touched from window procedures
//! dispatched by the loop; nested messages (sent while the state is in use)
//! never touch it, and any that would are reposted or dropped.
//!
//! The "+N" flyout (`strip::flyout`) is another window of this thread,
//! owned by the control window; its procedure and drawing are here, next
//! to the state they share with the strip.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use windows::core::{w, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW, MonitorFromRect,
    ScreenToClient, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    BLENDFUNCTION, DIB_RGB_COLORS, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY,
    POWERBROADCAST_SETTING,
};
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSRegisterSessionNotification, WTSSessionInfoEx,
    WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION, WTSINFOEXW, WTS_CURRENT_SESSION,
    WTS_SESSIONSTATE_LOCK,
};
use windows::Win32::System::SystemServices::GUID_SESSION_DISPLAY_STATUS;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Controls::{
    InitCommonControlsEx, ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, TOOLTIPS_CLASSW, TTF_ABSOLUTE,
    TTF_TRACK, TTM_ADDTOOLW, TTM_GETBUBBLESIZE, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE,
    TTM_TRACKPOSITION, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::Input::Touch::{CloseGestureInfoHandle, HGESTUREINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetForegroundWindow,
    GetMessageW, GetWindow, GetWindowRect, IsChild, IsWindow, IsWindowVisible, KillTimer,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
    TrackPopupMenuEx, TranslateMessage, CW_USEDEFAULT, EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_LOCATIONCHANGE, GW_CHILD, HWND_TOP, IDC_ARROW, MA_NOACTIVATE, MF_SEPARATOR,
    MF_STRING, MSG, OBJID_CLIENT, OBJID_WINDOW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, ULW_ALPHA,
    USER_TIMER_MAXIMUM, WINDOW_STYLE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP,
    WM_APPCOMMAND, WM_CHANGEUISTATE, WM_CHAR, WM_COMMAND, WM_CONTEXTMENU, WM_DPICHANGED,
    WM_DPICHANGED_AFTERPARENT, WM_GESTURE, WM_HELP, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SYSCHAR, WM_SYSCOMMAND,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP,
    WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOPARENTNOTIFY,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_WINDOW_HANDLE, PBT_POWERSETTINGCHANGE, WM_POWERBROADCAST,
};
use windows::Win32::UI::WindowsAndMessaging::{PA_NOACTIVATE, WM_POINTERACTIVATE};
use windows::Win32::UI::WindowsAndMessaging::{WA_INACTIVE, WM_ACTIVATE, WM_CLOSE};
use windows::Win32::UI::WindowsAndMessaging::{
    WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

use crate::display::Frame;
use crate::link::View;
use crate::scheduler::{OnScreen, SchedulerHandle};
use crate::settings_window::FOCUS_UPDATE;
use crate::strip::covers::Covers;
use crate::strip::flyout::{ButtonLatch, Flyout, FlyoutKey, FLYOUT_CLASS};
use crate::strip::layout::{
    self, Area, ButtonMark, Hit, Measure, Metrics, PlacedSlot, Pointer, RotationState, StripLayout,
    FLYOUT_PAD_DIP, FLYOUT_ROW_DIP, FLYOUT_SPACING_DIP, SLOT_PAD_DIP,
};
use crate::strip::model::{SlotKind, SlotState, StripModel};
use crate::strip::motion::{Moment, Motion, Room};
use crate::strip::placement::{self, Buttons, Limits, Neighbour, Place, TaskbarInfo};
use crate::strip::render::{output_for, Bitmap, Renderer};
use crate::strip::theme::{self, Palette};
use crate::strip::uia::{ButtonQuery, UiaWorker};
use crate::strip::{RenderKey, StripEvent};
use crate::update::short_version;

/// Drain the event channel.
const WM_APP_EVENTS: u32 = WM_APP;
/// Something on the taskbar may have moved: run a debounced placement tick.
const WM_APP_TICK: u32 = WM_APP + 1;
/// The UI Automation worker stored a result.
const WM_APP_BUTTONS: u32 = WM_APP + 2;
/// The icon worker finished a custom icon.
const WM_APP_ICONS: u32 = WM_APP + 3;
/// The flyout lost the activation: close it unless it got it back.
const WM_APP_FLYOUT_FOCUS: u32 = WM_APP + 4;
/// The screen went off (wParam 1) or came on (0).
const WM_APP_SCREEN: u32 = WM_APP + 5;
/// The strip-creation warning is logged at most this often.
const CREATE_WARN_INTERVAL: Duration = Duration::from_secs(60);
/// Not exported by the `windows` features in use.
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_NCXBUTTONDOWN: u32 = 0x00AB;
const WM_NCXBUTTONUP: u32 = 0x00AC;
const WM_NCXBUTTONDBLCLK: u32 = 0x00AD;

const T_FALLBACK: usize = 1;
const T_DEBOUNCE: usize = 2;
const T_ROTATE: usize = 3;
const T_TOOLTIP: usize = 4;
const T_ANIMATE: usize = 5;
const FALLBACK_MS: u32 = 5000;
const DEBOUNCE_MS: u32 = 250;
/// Hover delay before the tooltip shows.
const TOOLTIP_MS: u32 = 400;
/// Tooltip lines wrap at this width (DIPs); it also enables `\n` breaks.
const TOOLTIP_MAX_WIDTH_DIP: f32 = 320.0;
/// Space between the strip and its tooltip (DIPs).
const TOOLTIP_GAP_DIP: f32 = 4.0;
/// One wheel notch.
const WHEEL_DELTA: i32 = 120;

/// Menu command ids. `ID_QUIT` and those of [`settings_command`] are also
/// accepted as a `WM_COMMAND` posted to the control window.
const ID_REFRESH: u32 = 1;
const ID_HIDE: u32 = 2;
const ID_QUIT: u32 = 3;
const ID_WIDGET_SETTINGS: u32 = 4;
const ID_OPEN_SETTINGS: u32 = 5;
const ID_UPDATE: u32 = 6;
/// Not in the menu: only posted by another start.
const ID_WHATS_NEW: u32 = 7;
/// A WM_TIMER can fire a little early; this keeps such a tick from missing
/// a rotation that is due.
const ROTATE_SLACK: Duration = Duration::from_millis(100);
/// Shortest wait the rotation timer is armed with.
const ROTATE_MIN_MS: u32 = 50;

const CTL_CLASS: PCWSTR = w!("PerchbarStripControl");
const STRIP_CLASS: PCWSTR = w!("PerchbarStrip");

/// The control window, for [`wake`] from other threads. 0 until created.
static CTL: AtomicIsize = AtomicIsize::new(0);
/// The registered `TaskbarCreated` message.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// The current taskbar HWND, for the WinEvent filter. 0 when unknown.
static TASKBAR: AtomicIsize = AtomicIsize::new(0);

/// Wakes the strip thread so it drains the channel. Non-blocking.
pub fn wake() {
    let ctl = CTL.load(Ordering::Acquire);
    if ctl != 0 {
        // SAFETY: posting to a window handle is safe even if it was destroyed.
        unsafe {
            let _ = PostMessageW(Some(HWND(ctl as _)), WM_APP_EVENTS, WPARAM(0), LPARAM(0));
        }
    }
}

/// Has the strip draw an icon or cover that is ready.
pub fn image_ready() {
    post_to_ctl(WM_APP_ICONS);
}

/// See [`crate::strip::open_running_settings`].
pub fn open_running_settings(view: Option<View>) -> bool {
    // SAFETY: plain window lookup and a posted message, no pointers.
    unsafe {
        let Ok(ctl) = FindWindowW(CTL_CLASS, None) else {
            return false;
        };
        // This process was just started by the user, so it may hand the
        // foreground to the one that opens the window.
        let _ = AllowSetForegroundWindow(placement::window_pid(ctl));
        let cmd = WPARAM(settings_command(view) as usize);
        PostMessageW(Some(ctl), WM_COMMAND, cmd, LPARAM(0)).is_ok()
    }
}

/// The command that opens the settings window at `view`.
fn settings_command(view: Option<View>) -> u32 {
    match view {
        None => ID_OPEN_SETTINGS,
        Some(View::Update) => ID_UPDATE,
        Some(View::WhatsNew) => ID_WHATS_NEW,
    }
}

/// What command `id` shows in the settings window. None when it is another
/// command.
fn settings_view(id: u32) -> Option<Option<View>> {
    [None, Some(View::Update), Some(View::WhatsNew)]
        .into_iter()
        .find(|view| settings_command(*view) == id)
}

struct State {
    rx: Receiver<StripEvent>,
    sched: Option<SchedulerHandle>,
    ctl: HWND,
    strip: Option<HWND>,
    taskbar: Option<HWND>,
    /// The processes `hooks` listen to (see [`hook_pids`]).
    hooked_pids: Vec<u32>,
    hooks: Vec<HWINEVENTHOOK>,
    renderer: Renderer,
    model: StripModel,
    rot: RotationState,
    hover: Option<String>,
    /// The pointer in client pixels of the strip, while it is over it.
    pointer_at: Option<(i32, i32)>,
    tracking_mouse: bool,
    dark: bool,
    palette: Palette,
    info: Option<TaskbarInfo>,
    /// Other apps' widgets on the taskbar, as of the last tick.
    neighbours: Vec<Neighbour>,
    /// The end of the taskbar the user picked, and the room to leave there.
    place: Place,
    /// Whether slots that rotate get dots.
    dots: bool,
    /// The newer version of Perchbar, for the menu.
    update: Option<String>,
    /// Length of the strip with every slot shown, in DIPs, and the column
    /// it was measured for. `None` when the model or `dots` changed.
    full_length: Option<(Option<f32>, f32)>,
    /// The limits of the last refresh.
    limits: Option<Limits>,
    layout: StripLayout,
    /// Length of the drawn strip along the taskbar.
    length_px: i32,
    key: Option<RenderKey>,
    pos: Option<(i32, i32, i32, i32)>,
    debounce_pending: bool,
    uia: UiaWorker,
    /// Last UI Automation result for the current taskbar; `None` until the
    /// first one arrives (the placement fallback guess applies meanwhile).
    buttons: Option<Buttons>,
    last_create_warn: Option<Instant>,
    /// Ends the whole app; taken when "Quit Perchbar" runs.
    on_quit: Option<Box<dyn FnOnce() + Send>>,
    /// Opens the settings window, focused on an instance or not. Returns
    /// at once.
    on_open_settings: OpenSettings,
    /// Sends a click on a button to the scheduler: instance id, action.
    on_action: OnAction,
    quitting: bool,
    /// When each instance's output last changed, for stale tooltips.
    updated: HashMap<String, DateTime<Local>>,
    /// Wheel movement not yet worth a whole step.
    wheel_acc: i32,
    /// Where the left button went down, until it comes up.
    left: Option<Press>,
    right: ButtonLatch,
    tooltip: Option<HWND>,
    /// The button the tooltip is for or waits for, by its place in the frame.
    tooltip_button: Option<usize>,
    /// Text and position of the tooltip on screen; `None` while hidden.
    tooltip_shown: Option<(String, RECT)>,
    /// The "+N" flyout.
    flyout: Flyout,
    /// Text that slides.
    motion: Motion,
    /// Nobody sees the taskbar while the PC is locked, so nothing is drawn.
    locked: bool,
    /// The screen is off.
    screen_off: bool,
    /// Has Windows tell when the screen goes off or comes on.
    screen_notice: Option<HPOWERNOTIFY>,
    /// What the scheduler was last told.
    on_screen: Option<OnScreen>,
    /// The wait `T_ANIMATE` was last armed with; `None` while it is stopped.
    animate_in: Option<Duration>,
}

/// Opens the settings window (see [`crate::strip::spawn`]).
pub(super) type OpenSettings = Box<dyn Fn(Option<String>) + Send + Sync>;

type OnAction = Box<dyn Fn(&str, &str)>;

/// Where a left press began. The release acts only on the same thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Press {
    Button { instance_id: String, action: String },
    Disabled,
    Elsewhere,
}

impl Press {
    fn on(button: Option<ShownButton>) -> Press {
        match button {
            Some(b) if b.disabled => Press::Disabled,
            Some(b) => Press::Button {
                instance_id: b.instance_id,
                action: b.action,
            },
            None => Press::Elsewhere,
        }
    }
}

/// A button on screen.
#[derive(Debug, Clone, PartialEq)]
struct ShownButton {
    instance_id: String,
    /// Its place in the blocks of the frame.
    index: usize,
    action: String,
    label: String,
    disabled: bool,
    /// Where it is drawn, in DIPs from the top left of its slot.
    drawn: Area,
}

/// How a button under the pointer is marked, with `press` the left press
/// going on. A disabled one is not.
fn mark(button: Option<ShownButton>, press: Option<&Press>) -> Option<ButtonMark> {
    let button = button.filter(|b| !b.disabled)?;
    let index = button.index;
    let pressed = press == Some(&Press::on(Some(button)));
    Some(ButtonMark { index, pressed })
}

/// The button of a placed slot at `at`, in DIPs from its top left. `size` is
/// how large the slot is drawn; `column` as in [`layout::button_areas`].
fn button_under(
    slot: &PlacedSlot,
    model: &StripModel,
    size: (f32, f32),
    column: bool,
    at: (f32, f32),
    m: &dyn Measure,
) -> Option<ShownButton> {
    let shown = slot.frame.as_ref()?;
    let (out, _) = output_for(model, &shown.instance_id)?;
    let frame = out.frames.get(shown.frame_index)?;
    let areas = layout::button_areas(frame, size.0, size.1, slot.dots, column, m);
    let index = layout::button_at(&areas, at.0, at.1)?;
    let button = frame.blocks[index].button()?;
    Some(ShownButton {
        instance_id: shown.instance_id.clone(),
        index,
        action: button.action.into(),
        label: button.label.into(),
        disabled: button.disabled,
        drawn: areas.iter().find(|a| a.index == index)?.drawn,
    })
}

/// One entry of a popup menu.
#[derive(Debug, Clone, PartialEq)]
enum MenuItem {
    Command(u32, String),
    Separator,
}

/// A popup menu to show, plus what its commands act on. Built under the
/// state, shown with the state released (the menu runs a modal loop that
/// dispatches our other messages), then handed back with the chosen id.
#[derive(Debug, Default)]
struct MenuSpec {
    items: Vec<MenuItem>,
    /// The instance "Refresh now", "Widget settings" and "Hide this widget"
    /// act on.
    target: Option<String>,
}

/// How much of the UI Automation search a tick asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Search {
    /// Always re-search the app buttons.
    Always,
    /// Only when the taskbar row changed (auto-hide moves are vertical).
    IfRowChanged,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Runs `f` on the state unless it is missing or already in use.
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| {
        let mut guard = s.try_borrow_mut().ok()?;
        guard.as_mut().map(f)
    })
}

/// The strip thread's body.
pub(super) fn run(
    rx: Receiver<StripEvent>,
    sched: SchedulerHandle,
    covers: Arc<Covers>,
    on_quit: Box<dyn FnOnce() + Send>,
    on_open_settings: OpenSettings,
) {
    // Explorer's taskbar is per-monitor v2 aware; a child must match it.
    // SAFETY: thread-level setting with a constant argument.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if previous.0.is_null() {
        log::warn!("cannot make the strip thread per-monitor DPI aware");
    }
    match setup(rx, sched, covers, on_quit, on_open_settings) {
        Ok(()) => message_loop(),
        Err(e) => log::error!("cannot start the taskbar strip: {e}"),
    }
    CTL.store(0, Ordering::Release);
    TASKBAR.store(0, Ordering::Release);
    STATE.with(|s| s.borrow_mut().take());
}

/// Registers the classes of our own windows.
fn register_classes() -> windows::core::Result<()> {
    // SAFETY: class registration with valid arguments.
    unsafe {
        let hinst = GetModuleHandleW(None)?.into();
        let cursor = LoadCursorW(None, IDC_ARROW)?;
        for (name, proc_) in [
            (
                CTL_CLASS,
                ctl_proc as unsafe extern "system" fn(_, _, _, _) -> _,
            ),
            (STRIP_CLASS, strip_proc),
            (FLYOUT_CLASS, flyout_proc),
        ] {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc_),
                hInstance: hinst,
                lpszClassName: name,
                hCursor: cursor,
                ..Default::default()
            };
            // Fails harmlessly if the class already exists.
            RegisterClassW(&wc);
        }
    }
    Ok(())
}

fn setup(
    rx: Receiver<StripEvent>,
    sched: SchedulerHandle,
    covers: Arc<Covers>,
    on_quit: Box<dyn FnOnce() + Send>,
    on_open_settings: OpenSettings,
) -> windows::core::Result<()> {
    // SAFETY: class registration and window creation with valid arguments.
    let ctl = unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_WIN95_CLASSES,
        };
        if !InitCommonControlsEx(&icc).as_bool() {
            log::warn!("cannot load common controls; tooltips may not show");
        }
        let hinst = GetModuleHandleW(None)?.into();
        register_classes()?;
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::Release,
        );
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CTL_CLASS,
            w!("Perchbar"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        )?
    };
    let renderer = Renderer::with_icon_notify(Arc::new(image_ready), covers)?;
    let uia = UiaWorker::start(|| post_to_ctl(WM_APP_BUTTONS));
    let clicks = sched.clone();
    let state = State::new(
        rx,
        Some(sched),
        ctl,
        renderer,
        uia,
        on_quit,
        on_open_settings,
        Box::new(move |id, action| clicks.click(id, action)),
    );
    STATE.with(|s| *s.borrow_mut() = Some(state));
    CTL.store(ctl.0 as isize, Ordering::Release);
    // SAFETY: our own window; undone in `quit`.
    if let Err(e) = unsafe { WTSRegisterSessionNotification(ctl, NOTIFY_FOR_THIS_SESSION) } {
        log::warn!("the strip keeps moving while the PC is locked: {e}");
    }
    // Windows tells how it is now at once, and then every change.
    // SAFETY: our own window and a constant; undone in `quit`.
    let notice = unsafe {
        RegisterPowerSettingNotification(
            ctl.into(),
            &GUID_SESSION_DISPLAY_STATUS,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    };
    match notice {
        Ok(notice) => {
            with_state(|s| s.screen_notice = Some(notice));
        }
        Err(e) => log::warn!("widgets do not wait while the screen is off: {e}"),
    }
    // SAFETY: timer on our own window.
    unsafe { SetTimer(Some(ctl), T_FALLBACK, FALLBACK_MS, None) };
    with_state(|s| {
        s.tick(Search::Always);
        // Models published before the window existed are waiting.
        s.drain();
    });
    Ok(())
}

fn message_loop() {
    let mut msg = MSG::default();
    // SAFETY: standard message loop; GetMessageW returns -1 on error, 0 on quit.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

impl State {
    /// The state before the first tick: no strip and no taskbar yet.
    #[allow(clippy::too_many_arguments)]
    fn new(
        rx: Receiver<StripEvent>,
        sched: Option<SchedulerHandle>,
        ctl: HWND,
        renderer: Renderer,
        uia: UiaWorker,
        on_quit: Box<dyn FnOnce() + Send>,
        on_open_settings: OpenSettings,
        on_action: OnAction,
    ) -> Self {
        let (dark, palette) = theme::current();
        State {
            rx,
            sched,
            ctl,
            strip: None,
            taskbar: None,
            hooked_pids: Vec::new(),
            hooks: Vec::new(),
            renderer,
            model: StripModel::default(),
            rot: RotationState::default(),
            hover: None,
            pointer_at: None,
            tracking_mouse: false,
            dark,
            palette,
            info: None,
            neighbours: Vec::new(),
            place: Place::default(),
            dots: true,
            update: None,
            full_length: None,
            limits: None,
            layout: StripLayout::default(),
            length_px: 0,
            key: None,
            pos: None,
            debounce_pending: false,
            uia,
            buttons: None,
            last_create_warn: None,
            on_quit: Some(on_quit),
            on_open_settings,
            on_action,
            quitting: false,
            updated: HashMap::new(),
            wheel_acc: 0,
            left: None,
            right: ButtonLatch::default(),
            tooltip: None,
            tooltip_button: None,
            tooltip_shown: None,
            flyout: Flyout::default(),
            motion: Motion::new(animation_effects()),
            locked: false,
            screen_off: false,
            screen_notice: None,
            on_screen: None,
            animate_in: None,
        }
    }

    fn drain(&mut self) {
        let mut latest = None;
        let mut place = None;
        let mut dots = self.dots;
        loop {
            match self.rx.try_recv() {
                Ok(StripEvent::Model(m)) => latest = Some(m),
                Ok(StripEvent::Place(p)) => place = Some(p),
                Ok(StripEvent::Dots(on)) => dots = on,
                Ok(StripEvent::Update(version)) => self.update = version,
                Ok(StripEvent::Quit) | Err(TryRecvError::Disconnected) => {
                    self.quit();
                    return;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        if let Some(p) = place.filter(|&p| p != self.place) {
            self.place = p;
            self.refresh();
            self.sync_tooltip();
        }
        if dots != self.dots {
            self.dots = dots;
            self.full_length = None;
            self.refresh();
            // On the side of the screen the slots moved.
            self.sync_tooltip();
        }
        if let Some(m) = latest {
            let old = std::mem::replace(&mut self.model, m);
            self.full_length = None;
            // Widget files may have changed; icons re-resolve off-thread.
            self.renderer.invalidate_icons();
            note_updates(&old, &self.model, Local::now(), &mut self.updated);
            self.rotate();
            self.sync_tooltip();
        }
    }

    /// Arms `T_ROTATE` for the earliest rotation due across all slots and
    /// frames (one-shot: `rotate` re-arms it), or stops it when nothing
    /// rotates.
    fn update_rotation_timer(&mut self) {
        let slide = |id: &str, f: &Frame| self.motion.slide_end(id, f, &self.renderer);
        let next = self.rot.next_due(&self.model, &slide);
        // SAFETY: timers on our own window; SetTimer replaces an existing one.
        unsafe {
            match next {
                Some(at) => {
                    let wait = at.saturating_duration_since(Instant::now());
                    let ms = u32::try_from(wait.as_millis())
                        .unwrap_or(u32::MAX)
                        .max(ROTATE_MIN_MS);
                    SetTimer(Some(self.ctl), T_ROTATE, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(self.ctl), T_ROTATE);
                }
            }
        }
    }

    /// Steps every slot that is due and redraws. The timer comes last: how
    /// long a frame stays depends on the room the refresh gave it.
    fn rotate(&mut self) {
        self.rotate_at(Instant::now());
    }

    fn rotate_at(&mut self, now: Instant) {
        // Text that just changed starts its slide before anyone asks when
        // that ends.
        self.motion.observe(&self.model, &self.rot, now);
        let slide = |id: &str, f: &Frame| self.motion.slide_end(id, f, &self.renderer);
        self.rot.tick(&self.model, now + ROTATE_SLACK, &slide);
        self.refresh_at(now);
        self.update_rotation_timer();
    }

    /// Something on screen moved a pixel, or a slide is over: then the next
    /// frame comes at once, not after another look at the start of the text.
    fn animate_at(&mut self, now: Instant) {
        self.rotate_at(now);
    }

    /// The PC was locked, or unlocked: then everything is drawn as it is by
    /// now.
    fn set_locked(&mut self, locked: bool) {
        if locked == self.locked {
            return;
        }
        log::debug!("the PC is locked: {locked}");
        self.locked = locked;
        if locked {
            self.arm_animation(Instant::now());
            self.tell_on_screen();
        } else {
            self.rotate();
            self.schedule_tick();
        }
    }

    /// The screen went off or came on. The strip stays as it is, but what only
    /// matters to someone who looks can wait.
    fn set_screen_off(&mut self, off: bool) {
        if off != self.screen_off {
            log::debug!("the screen is off: {off}");
            self.screen_off = off;
            self.tell_on_screen();
        }
    }

    /// Tells the scheduler which widgets someone can see, when that changed.
    fn tell_on_screen(&mut self) {
        let now = self.now_on_screen();
        if self.on_screen.as_ref() == Some(&now) {
            return;
        }
        if let Some(sched) = &self.sched {
            sched.on_screen(now.clone());
        }
        self.on_screen = Some(now);
    }

    fn now_on_screen(&self) -> OnScreen {
        let taskbar = self
            .strip
            .and(self.info)
            .is_some_and(|i| !i.hidden && !i.covered);
        if !taskbar || self.locked || self.screen_off {
            return OnScreen::Nothing;
        }
        // With very little room a slot is in neither: then there is not even "+N".
        let lay = &self.layout;
        let drawn = |id: &String| {
            lay.items.iter().any(|p| p.slot_id == *id)
                || (self.flyout.open && lay.overflow.contains(id))
        };
        let slots = self.model.slots.iter().filter(|s| drawn(&s.id));
        let shown = slots.filter_map(|s| match &s.kind {
            SlotKind::Single { instance_id, .. } => Some(instance_id.clone()),
            SlotKind::Group { members, .. } => {
                let index = self.rot.group_index.get(&s.id).copied().unwrap_or(0);
                let member = members.get(index % members.len().max(1))?;
                Some(member.instance_id.clone())
            }
        });
        OnScreen::Instances(shown.collect())
    }

    /// Without the message about unlocking, the strip would stand still for
    /// good.
    fn check_lock(&mut self) {
        if self.locked && !session_locked() {
            self.set_locked(false);
        }
    }

    /// Follows "Animation effects" in the Windows settings.
    fn reload_animation_effects(&mut self) {
        let on = animation_effects();
        if on != self.motion.enabled {
            log::info!("animation effects changed (on: {on})");
            self.motion.enabled = on;
            self.rotate();
        }
    }

    fn schedule_tick(&mut self) {
        if !self.debounce_pending {
            self.debounce_pending = true;
            // SAFETY: timer on our own window.
            unsafe { SetTimer(Some(self.ctl), T_DEBOUNCE, DEBOUNCE_MS, None) };
        }
    }

    fn reload_theme(&mut self) {
        let (dark, palette) = theme::current();
        if (dark, palette) != (self.dark, self.palette) {
            log::info!("taskbar theme changed (dark: {dark})");
            self.dark = dark;
            self.palette = palette;
            // The key holds `dark` only; the accent may change on its own.
            self.key = None;
            self.refresh();
        }
    }

    fn strip_alive(&self) -> bool {
        // SAFETY: IsWindow accepts any handle.
        self.strip
            .is_some_and(|h| unsafe { IsWindow(Some(h)) }.as_bool())
    }

    /// Re-reads the taskbar (Win32 only, never blocking on Explorer),
    /// recreating the strip or hooks when Explorer restarted, then
    /// repositions and redraws as needed. The app button search is handed to
    /// the UI Automation worker; its result arrives as `WM_APP_BUTTONS`.
    fn tick(&mut self, search: Search) {
        let Some(taskbar) = placement::taskbar_hwnd() else {
            self.info = None;
            TASKBAR.store(0, Ordering::Release);
            self.close_flyout(false);
            self.tell_on_screen();
            return;
        };
        let mut search = search;
        if self.taskbar != Some(taskbar) || !self.strip_alive() {
            self.recreate(taskbar);
            search = Search::Always;
        }
        TASKBAR.store(taskbar.0 as isize, Ordering::Release);
        let info = placement::read(taskbar, self.buttons.as_ref());
        let neighbours = match &info {
            Some(i) => placement::neighbours(taskbar, i),
            None => Vec::new(),
        };
        let explorer = placement::window_pid(taskbar);
        self.observe(taskbar, explorer, info, neighbours, search);
    }

    /// Takes over what a tick read from the taskbar: follows other widgets
    /// and their processes, notices a turned taskbar, asks for the app
    /// buttons and refreshes. `explorer` is the taskbar's process.
    fn observe(
        &mut self,
        taskbar: HWND,
        explorer: u32,
        info: Option<TaskbarInfo>,
        neighbours: Vec<Neighbour>,
        search: Search,
    ) {
        if neighbours != self.neighbours {
            log::debug!("other widgets on the taskbar: {neighbours:?}");
            self.neighbours = neighbours;
        }
        let pids = hook_pids(explorer, self.neighbours.iter().map(|n| n.pid));
        if explorer != 0 && pids != self.hooked_pids {
            self.rehook(pids);
        }
        let row_changed = match (&self.info, &info) {
            (Some(a), Some(b)) => !placement::same_row(a, b),
            _ => true,
        };
        if let (Some(a), Some(b)) = (&self.info, &info) {
            if placement::changed_edge(a, b) {
                self.forget_pointer();
            }
        }
        self.info = info;
        log::debug!("taskbar: {:?}", self.info);
        if let Some(i) = info {
            if search == Search::Always || row_changed {
                self.uia.request(ButtonQuery {
                    taskbar: taskbar.0 as isize,
                    vertical: i.vertical,
                    taskbar_rect: i.taskbar,
                    tray_left: i.tray_left,
                });
            }
        }
        self.refresh();
        // Another widget or a wider tray moves the strip.
        self.sync_tooltip();
    }

    /// Redraws when the icon worker delivered something visible.
    fn on_icons(&mut self) {
        if self.renderer.poll_icons() {
            self.key = None;
            self.flyout.key = None;
            self.refresh();
        }
    }

    /// Applies a finished UI Automation search.
    fn on_buttons(&mut self) {
        let Some(result) = self.uia.take_result() else {
            return;
        };
        let current = self.taskbar.map(|h| h.0 as isize);
        if Some(result.query.taskbar) != current {
            return;
        }
        log::debug!("app buttons: {:?}", result.buttons);
        // A failed search keeps the last good edge.
        if let Some(buttons) = result.buttons {
            if let Some(info) = self.info.as_mut() {
                info.set_buttons(&buttons);
            }
            self.buttons = Some(buttons);
            self.refresh();
            self.sync_tooltip();
        }
    }

    fn recreate(&mut self, taskbar: HWND) {
        if self.strip_alive() {
            if let Some(old) = self.strip.take() {
                // SAFETY: our own window.
                let _ = unsafe { DestroyWindow(old) };
            }
        }
        if self.taskbar != Some(taskbar) {
            // A new taskbar: the old button edge means nothing.
            self.buttons = None;
            self.info = None;
        }
        // SAFETY: creates a child of the taskbar with our registered class.
        // WS_EX_NOPARENTNOTIFY: creating or destroying the strip must not send
        // WM_PARENTNOTIFY to Explorer, which blocks if Explorer is hung.
        let created = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY,
                STRIP_CLASS,
                w!("Perchbar"),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(taskbar),
                None,
                GetModuleHandleW(None).ok().map(Into::into),
                None,
            )
        };
        match created {
            Ok(h) => {
                log::info!("strip attached to taskbar {:?}", taskbar.0);
                self.strip = Some(h);
            }
            Err(e) => {
                let now = Instant::now();
                let quiet = self
                    .last_create_warn
                    .is_some_and(|t| now.duration_since(t) < CREATE_WARN_INTERVAL);
                if quiet {
                    log::debug!("cannot create the strip window: {e}");
                } else {
                    log::warn!("cannot create the strip window: {e}");
                    self.last_create_warn = Some(now);
                }
                self.strip = None;
            }
        }
        self.taskbar = Some(taskbar);
        self.key = None;
        self.pos = None;
        self.hover = None;
        self.pointer_at = None;
        self.tracking_mouse = false;
        self.left = None;
        self.right.clear();
        self.rot.paused_slot = None;
        self.hide_tooltip();
        // The flyout is our own top-level window, so it outlives Explorer;
        // its anchor on the old taskbar is gone.
        self.close_flyout(false);
    }

    fn unhook(&mut self) {
        for h in self.hooks.drain(..) {
            // SAFETY: hooks we installed.
            let _ = unsafe { UnhookWinEvent(h) };
        }
    }

    /// Listens for window events of these processes only.
    fn rehook(&mut self, pids: Vec<u32>) {
        self.unhook();
        for &pid in &pids {
            self.hook(pid);
        }
        self.hooked_pids = pids;
    }

    fn hook(&mut self, pid: u32) {
        for (min, max) in [
            // Create, destroy, show and hide.
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        ] {
            // SAFETY: out-of-context hook delivered to this thread's loop.
            let h = unsafe {
                SetWinEventHook(
                    min,
                    max,
                    None,
                    Some(win_event),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if h.is_invalid() {
                log::warn!("cannot hook taskbar events for process {pid}");
            } else {
                self.hooks.push(h);
            }
        }
    }

    /// The room the strip has on the taskbar now.
    fn limits(&mut self, info: &TaskbarInfo) -> Limits {
        let mut rects: Vec<RECT> = self.neighbours.iter().map(|n| n.rect).collect();
        if let Some(b) = &self.buttons {
            if b.vertical == info.vertical {
                rects.extend(&b.before_start);
            }
        }
        let column = info.column_dip();
        let full = match self.full_length {
            Some((c, full)) if c == column => full,
            _ => layout::full_length(&self.model, column, self.dots, &self.renderer),
        };
        self.full_length = Some((column, full));
        let needed = (full * info.scale()).ceil() as i32;
        placement::limits(info, &rects, self.place, needed)
    }

    fn render_key(&self, info: &TaskbarInfo, limits: &Limits) -> RenderKey {
        RenderKey {
            generation: self.model.generation,
            dots: self.dots,
            groups: sorted(&self.rot.group_index),
            frames: sorted(&self.rot.frame_index),
            moving: Vec::new(),
            hover: self.hover.clone(),
            button: None,
            dark: self.dark,
            dpi: info.dpi,
            vertical: info.vertical,
            height: info.height(),
            available: placement::available_px(info, limits),
        }
    }

    /// Redraws when the key changed, then moves, shows or hides the strip,
    /// then does the same for an open flyout.
    fn refresh(&mut self) {
        self.refresh_at(Instant::now());
    }

    fn refresh_at(&mut self, now: Instant) {
        self.motion.observe(&self.model, &self.rot, now);
        if self.locked {
            return;
        }
        self.refresh_strip(now);
        self.refresh_flyout(now);
        self.tell_on_screen();
    }

    fn refresh_strip(&mut self, now: Instant) {
        let (Some(strip), Some(info), Some(taskbar)) = (self.strip, self.info, self.taskbar) else {
            return;
        };
        let limits = self.limits(&info);
        if self.limits != Some(limits) {
            log::debug!("the strip may use {}..{}", limits.left, limits.right);
            if self.limits.is_some_and(|l| l.side != limits.side) {
                self.forget_pointer();
            }
            self.limits = Some(limits);
        }
        let mut key = self.render_key(&info, &limits);
        if let Some(last) = &self.key {
            key.moving.clone_from(&last.moving);
            key.button = last.button;
        }
        let scale = info.scale();
        let metrics = Metrics {
            vertical: info.vertical,
            height_dip: info.height() as f32 / scale,
            scale,
            available_dip: key.available as f32 / scale,
            dots: self.dots,
        };
        // What moves and the button under the pointer change no slot, so then the layout stays.
        let new_layout = (self.key.as_ref() != Some(&key))
            .then(|| layout::layout(&self.model, &self.rot, &metrics, &self.renderer));
        let lay = new_layout.as_ref().unwrap_or(&self.layout);
        self.motion.rooms = lay.items.iter().filter_map(|p| room(p, &metrics)).collect();
        let moment = Moment::new(&self.model, &self.motion, now);
        // Nobody sees a hidden strip move.
        if !info.hidden || new_layout.is_some() {
            key.moving = moving(&lay.items, &self.model, &moment, scale, &self.renderer);
        }
        // The strip can grow or move under a pointer that stays where it is.
        let pointer = placement::compute(&info, &limits, layout::px(lay.width_dip, scale))
            .and_then(|to| self.pointer_when_at(to));
        let button = pointer.and_then(|at| self.strip_button(lay, self.hover.as_deref()?, at));
        key.button = mark(button, self.left.as_ref());
        let mut fresh: Option<Bitmap> = None;
        if self.key.as_ref() != Some(&key) {
            match self.renderer.render(
                lay,
                &self.model,
                &metrics,
                &self.palette,
                Pointer {
                    slot: self.hover.as_deref(),
                    button: key.button,
                },
                &moment,
            ) {
                Ok(bmp) => {
                    let (w, h) = (bmp.width, bmp.height);
                    self.length_px = if info.vertical { h } else { w };
                    if let Some(l) = new_layout {
                        self.layout = l;
                    }
                    self.key = Some(key);
                    fresh = Some(bmp);
                }
                // Keep showing the previous frame.
                Err(e) => log::warn!("strip render failed: {e}"),
            }
        }
        // SAFETY: window calls on our own strip and the live taskbar handle.
        unsafe {
            let visible = IsWindowVisible(strip).as_bool();
            match placement::compute(&info, &limits, self.length_px) {
                Some(pos) if self.length_px > 0 => {
                    let on_top = GetWindow(taskbar, GW_CHILD).ok() == Some(strip);
                    if self.pos != Some(pos) || !on_top || !visible {
                        let (x, y, w, h) = pos;
                        if let Err(e) = SetWindowPos(
                            strip,
                            Some(HWND_TOP),
                            x,
                            y,
                            w,
                            h,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        ) {
                            log::debug!("cannot position the strip: {e}");
                        }
                        self.pointer_at = self.pointer_when_at(pos);
                        self.pos = Some(pos);
                    }
                }
                _ => {
                    if visible {
                        let _ = ShowWindow(strip, SW_HIDE);
                    }
                    if self.pos.take().is_some() {
                        // Windows may not say that the pointer left.
                        self.forget_pointer();
                        self.tracking_mouse = false;
                        self.left = None;
                        self.right.clear();
                    }
                }
            }
        }
        if let Some(bmp) = fresh.filter(|b| b.width > 0 && b.height > 0) {
            if let Err(e) = present(strip, &bmp, None) {
                log::warn!("cannot update the strip: {e}");
            }
        }
    }

    /// Where the pointer is in the client pixels of the strip once that is at
    /// `to` on the taskbar.
    fn pointer_when_at(&self, to: (i32, i32, i32, i32)) -> Option<(i32, i32)> {
        let (x, y) = self.pointer_at?;
        let from = self.pos.unwrap_or(to);
        Some((x + from.0 - to.0, y + from.1 - to.1))
    }

    /// The button of slot `id` at client pixel `at` of a strip laid out as
    /// `lay`.
    fn strip_button(&self, lay: &StripLayout, id: &str, at: (i32, i32)) -> Option<ShownButton> {
        let info = self.info?;
        let slot = lay.items.iter().find(|p| p.slot_id == id)?;
        let scale = info.scale();
        let thick = info.height() as f32 / scale;
        let (x, y) = (at.0 as f32 / scale, at.1 as f32 / scale);
        let (size, at) = if info.vertical {
            ((thick, slot.width_dip), (x, y - slot.x_dip))
        } else {
            ((slot.width_dip, thick), (x - slot.x_dip, y))
        };
        button_under(slot, &self.model, size, info.vertical, at, &self.renderer)
    }

    /// The button at client pixel `at` of the flyout, in the row of `slot`,
    /// which is at `row`.
    fn row_button(&self, slot: &PlacedSlot, row: RECT, at: (i32, i32)) -> Option<ShownButton> {
        let scale = self.info?.scale();
        let dip = |px: i32| px as f32 / scale;
        let size = (dip(row.right - row.left), FLYOUT_ROW_DIP);
        let at = (dip(at.0 - row.left), dip(at.1 - row.top));
        button_under(slot, &self.model, size, false, at, &self.renderer)
    }

    /// The button of row `id` at client pixel `at` of the flyout as drawn.
    fn flyout_button(&self, id: &str, at: (i32, i32)) -> Option<ShownButton> {
        let rows = layout::flyout_rows(
            &self.model,
            &self.rot,
            &[id.into()],
            self.dots,
            &self.renderer,
        );
        self.row_button(rows.first()?, self.flyout.row_rect(id)?, at)
    }

    /// The button under the pointer on the strip.
    fn hovered_button(&self) -> Option<ShownButton> {
        self.strip_button(&self.layout, self.hover.as_deref()?, self.pointer_at?)
    }

    /// The button under the pointer in the flyout.
    fn hovered_flyout_button(&self) -> Option<ShownButton> {
        self.flyout_button(self.flyout.hover.as_deref()?, self.flyout.pointer_at?)
    }

    /// Where an open flyout goes: the "+N" item and the work area of its
    /// monitor in screen pixels, and the taskbar's edge. `None` when the
    /// strip or its "+N" is not on screen. Local queries only.
    fn flyout_anchor(&self) -> Option<(RECT, RECT, layout::Edge)> {
        let info = self.info.filter(|i| !i.hidden)?;
        let strip = self.strip?;
        self.pos?;
        let item = self.layout.overflow_item.as_ref()?;
        let scale = info.scale();
        let mut r = RECT::default();
        // SAFETY: our own window; valid out pointer.
        unsafe { GetWindowRect(strip, &mut r) }.ok()?;
        let strip = placement::along(&r, info.vertical);
        let anchor = RECT {
            left: strip.left + layout::px(item.x_dip, scale),
            right: strip.left + layout::px(item.x_dip + item.width_dip, scale),
            ..strip
        };
        let anchor = placement::along(&anchor, info.vertical);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: valid rect and out struct.
        unsafe {
            let mon = MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(mon, &mut mi).as_bool().then_some(())?;
        }
        let edge = layout::taskbar_edge(info.screen_rect(), mi.rcMonitor);
        Some((anchor, mi.rcWork, edge))
    }

    /// Brings an open flyout up to date, then waits for the next pixel that
    /// moves on it or on the strip. Only for `refresh_at`: with a strip drawn
    /// at another moment, the last step on it would be missed.
    fn refresh_flyout(&mut self, now: Instant) {
        self.draw_flyout(now);
        self.arm_animation(now);
    }

    /// Arms `T_ANIMATE` for the first moving block on screen that changes
    /// (firing refreshes, which arms it again), or stops it when nothing
    /// moves.
    fn arm_animation(&mut self, now: Instant) {
        let next = self.next_change(now);
        // SAFETY: timers on our own window; SetTimer replaces an existing one.
        unsafe {
            match next {
                Some(wait) => {
                    let ms = u32::try_from(wait.as_micros().div_ceil(1000))
                        .unwrap_or(u32::MAX)
                        .min(USER_TIMER_MAXIMUM);
                    SetTimer(Some(self.ctl), T_ANIMATE, ms, None);
                }
                None if self.animate_in.is_some() => {
                    let _ = KillTimer(Some(self.ctl), T_ANIMATE);
                }
                None => {}
            }
        }
        self.animate_in = next;
    }

    /// Time until something on screen moves by a pixel.
    fn next_change(&self, now: Instant) -> Option<Duration> {
        if self.locked {
            return None;
        }
        let scale = self.info.filter(|i| !i.hidden)?.scale();
        let moment = Moment::new(&self.model, &self.motion, now);
        let strip = self.key.as_ref().filter(|_| self.pos.is_some());
        let flyout = self.flyout.key.as_ref().filter(|_| self.flyout.open);
        let strip = strip.into_iter().flat_map(|k| &k.moving);
        strip
            .chain(flyout.into_iter().flat_map(|k| &k.moving))
            .filter_map(|(id, _)| {
                let (out, _) = output_for(&self.model, id)?;
                let index = self.rot.frame_index.get(id).copied().unwrap_or(0);
                let frame = out.frames.get(index % out.frames.len().max(1))?;
                moment.next_change(id, frame, scale, &self.renderer)
            })
            .min()
    }

    /// Redraws and places an open flyout when anything it shows changed,
    /// and closes it when there is nothing left to show or nowhere to
    /// show it.
    fn draw_flyout(&mut self, now: Instant) {
        if !self.flyout.open {
            return;
        }
        let anchor = self.flyout_anchor();
        let (Some((anchor, work, edge)), Some(info), Some(hwnd)) =
            (anchor, self.info, self.flyout.hwnd())
        else {
            self.close_flyout(false);
            return;
        };
        if self.layout.overflow.is_empty() {
            self.close_flyout(false);
            return;
        }
        self.flyout.clamp_scroll(self.layout.overflow.len());
        let mut key = FlyoutKey {
            generation: self.model.generation,
            dots: self.dots,
            groups: sorted(&self.rot.group_index),
            frames: sorted(&self.rot.frame_index),
            moving: Vec::new(),
            rows: self.layout.overflow.clone(),
            hover: self.flyout.hover.clone(),
            button: None,
            scroll: self.flyout.scroll,
            palette: self.palette,
            dpi: info.dpi,
            anchor,
            work,
            edge,
        };
        let scale = info.scale();
        let rows =
            layout::flyout_rows(&self.model, &self.rot, &key.rows, self.dots, &self.renderer);
        let widths: Vec<f32> = rows.iter().map(|r| r.width_dip).collect();
        let geo = layout::flyout_geometry(&widths, FLYOUT_ROW_DIP, scale, anchor, work, edge);
        let inner = layout::flyout_width_dip(&widths) - 2.0 * FLYOUT_PAD_DIP;
        let shown: Vec<(PlacedSlot, f32)> = rows
            .into_iter()
            .skip(key.scroll)
            .take(geo.rows.len())
            .enumerate()
            .map(|(i, mut p)| {
                p.x_dip = FLYOUT_PAD_DIP;
                p.width_dip = inner;
                let top = FLYOUT_PAD_DIP + i as f32 * (FLYOUT_ROW_DIP + FLYOUT_SPACING_DIP);
                (p, top)
            })
            .collect();
        let row = Metrics {
            vertical: false,
            height_dip: FLYOUT_ROW_DIP,
            scale,
            available_dip: inner,
            dots: self.dots,
        };
        let items = shown.iter().map(|(p, _)| p);
        let rooms = items.clone().filter_map(|p| room(p, &row));
        self.motion.rooms.extend(rooms);
        // Text slides when someone can see it, not while it is behind "+N".
        let instances = items.clone().filter_map(|p| p.frame.as_ref());
        let instances = instances.map(|f| f.instance_id.clone()).collect();
        for id in self.flyout.appeared(instances) {
            self.motion.restart(&id, now);
        }
        let moment = Moment::new(&self.model, &self.motion, now);
        key.moving = moving(items, &self.model, &moment, scale, &self.renderer);
        let pointer = self.flyout.pointer_when_at(&geo.rect);
        let hovered = shown.iter().zip(&geo.rows);
        let hovered = hovered
            .filter(|((p, _), _)| Some(&p.slot_id) == key.hover.as_ref())
            .find_map(|((p, _), &row)| self.row_button(p, row, pointer?));
        key.button = mark(hovered, self.flyout.left.as_ref());
        if self.flyout.key.as_ref() == Some(&key) {
            return;
        }
        let size = (
            geo.rect.right - geo.rect.left,
            geo.rect.bottom - geo.rect.top,
        );
        let bmp = match self.renderer.render_flyout(
            size,
            scale,
            &shown,
            &self.model,
            &self.palette,
            Pointer {
                slot: key.hover.as_deref(),
                button: key.button,
            },
            &moment,
        ) {
            Ok(b) => b,
            Err(e) => {
                // Keep showing the previous frame.
                log::warn!("flyout render failed: {e}");
                return;
            }
        };
        let at = POINT {
            x: geo.rect.left,
            y: geo.rect.top,
        };
        if let Err(e) = present(hwnd, &bmp, Some(at)) {
            log::warn!("cannot update the flyout: {e}");
            return;
        }
        self.flyout.pointer_at = pointer;
        self.flyout.drawn(key, geo);
    }

    /// A click on "+N": opens or closes the flyout.
    fn toggle_flyout(&mut self) {
        let recently = self.flyout.recently_deactivated(Instant::now());
        if plus_n_toggle(self.flyout.open, recently) {
            self.open_flyout();
        } else {
            self.close_flyout(false);
        }
    }

    /// Shows the flyout and gives it the focus, so it closes when the
    /// focus goes elsewhere. This thread just handled the click, so it may
    /// take the foreground.
    fn open_flyout(&mut self) {
        if self.layout.overflow.is_empty() {
            return;
        }
        let Some(hwnd) = self.flyout.window(self.ctl) else {
            return;
        };
        self.hide_tooltip();
        self.flyout.open = true;
        self.flyout.key = None;
        self.refresh();
        if !self.flyout.open {
            return;
        }
        log::debug!("flyout opened");
        // SAFETY: our own window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            if !SetForegroundWindow(hwnd).as_bool() {
                log::debug!("the flyout could not take the foreground");
            }
        }
    }

    /// Closes the flyout; `deactivated` when it lost the focus.
    fn close_flyout(&mut self, deactivated: bool) {
        if !self.flyout.open {
            self.flyout.close(deactivated);
            return;
        }
        log::debug!("flyout closed");
        if self.flyout.hover.is_some() {
            self.hide_tooltip();
        }
        self.flyout.close(deactivated);
        self.update_pause();
        self.tell_on_screen();
    }

    /// The flyout lost the activation; it closes unless it is the
    /// foreground window again by now.
    fn on_flyout_focus_lost(&mut self) {
        let hwnd = self.flyout.hwnd();
        // SAFETY: a local query.
        let foreground = unsafe { GetForegroundWindow() };
        if self.flyout.open && hwnd != Some(foreground) {
            self.close_flyout(true);
        }
    }

    fn on_flyout_mouse_move(&mut self, x: i32, y: i32) {
        if !self.flyout.tracking_mouse {
            if let Some(hwnd) = self.flyout.hwnd() {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: valid struct for our own window.
                self.flyout.tracking_mouse = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
            }
        }
        self.flyout.pointer_at = Some((x, y));
        let hover = self.flyout.row_at(x, y);
        if hover != self.flyout.hover {
            self.set_flyout_hover(hover);
        } else if self.button_under_pointer() != self.tooltip_button {
            self.restart_tooltip();
        }
    }

    fn on_flyout_mouse_leave(&mut self) {
        self.flyout.tracking_mouse = false;
        self.flyout.left = None;
        self.flyout.right.clear();
        self.flyout.pointer_at = None;
        self.set_flyout_hover(None);
    }

    /// What a left press or release at client pixel `at` of the flyout is on.
    fn flyout_press(&self, at: (i32, i32)) -> Press {
        let row = self.flyout.row_at(at.0, at.1);
        Press::on(row.and_then(|id| self.flyout_button(&id, at)))
    }

    fn on_flyout_left_down(&mut self, at: (i32, i32)) {
        self.flyout.left = Some(self.flyout_press(at));
        self.refresh();
    }

    fn on_flyout_left_up(&mut self, at: (i32, i32)) {
        self.flyout_release(at);
        self.refresh();
    }

    /// The left button comes up: acts when it went down on the same thing.
    fn flyout_release(&mut self, at: (i32, i32)) {
        let press = self.flyout.left.take();
        if press != Some(self.flyout_press(at)) {
            return;
        }
        match press {
            Some(Press::Button {
                instance_id,
                action,
            }) => self.click_button(&instance_id, &action),
            Some(Press::Elsewhere) => self.on_flyout_left_click(at.0, at.1),
            Some(Press::Disabled) | None => {}
        }
    }

    fn click_button(&self, instance_id: &str, action: &str) {
        log::debug!("click on a button of {instance_id}");
        (self.on_action)(instance_id, action);
    }

    /// The pointer went to or from a button of the same widget: that has a
    /// tooltip and a highlight of its own.
    fn restart_tooltip(&mut self) {
        self.hide_tooltip();
        self.arm_tooltip(true);
        self.refresh();
    }

    fn set_flyout_hover(&mut self, hover: Option<String>) {
        if hover != self.flyout.hover {
            log::debug!("flyout hover {hover:?}");
            self.flyout.hover = hover;
            self.flyout.wheel_acc = 0;
            self.update_pause();
            self.hide_tooltip();
            self.arm_tooltip(self.flyout.hover.is_some());
            self.refresh();
        }
    }

    /// Left click on a flyout row: the same as on the strip; a single
    /// widget's settings open and the flyout closes, a group steps on.
    fn on_flyout_left_click(&mut self, x: i32, y: i32) {
        let Some(id) = self.flyout.row_at(x, y) else {
            return;
        };
        log::debug!("left click on flyout row {id}");
        match left_click_action(
            &self.model,
            &self.rot,
            Hit::Slot(id),
            &self.on_open_settings,
        ) {
            LeftClick::Done => self.close_flyout(false),
            LeftClick::Advance(id) => {
                if self.rot.advance(&id, 1, &self.model) {
                    self.refresh();
                    self.sync_tooltip();
                }
            }
            LeftClick::Overflow => {}
        }
    }

    /// Right click on the flyout: the strip's menu for the row's widget.
    fn flyout_context_menu(&mut self, x: i32, y: i32) -> MenuSpec {
        self.hide_tooltip();
        let target = self
            .flyout
            .row_at(x, y)
            .and_then(|id| shown_instance(&self.model, &self.rot, &id));
        context_menu_spec(target, self.update.as_deref())
    }

    /// The wheel scrolls a flyout with more rows than fit; otherwise it
    /// steps the row under the pointer, as on the strip.
    fn on_flyout_wheel(&mut self, x: i32, y: i32, delta: i16) {
        let rows = self.layout.overflow.len();
        let steps = wheel_steps(&mut self.flyout.wheel_acc, delta);
        if steps == 0 {
            return;
        }
        if self.flyout.scrolls(rows) {
            if self.flyout.scroll_by(steps, rows) {
                self.flyout.key = None;
                // The row under the pointer is now another one; the drawn
                // rows move first so the hit test sees them.
                self.set_flyout_hover(None);
                self.refresh();
                let hover = self.flyout.row_at(x, y);
                self.set_flyout_hover(hover);
            }
        } else if let Some(id) = self.flyout.row_at(x, y) {
            if self.rot.advance(&id, steps, &self.model) {
                self.refresh();
                self.sync_tooltip();
            }
        }
    }

    /// The hovered slot, on the strip or in the flyout, does not rotate.
    fn update_pause(&mut self) {
        self.rot.paused_slot = self.flyout.hover.clone().or_else(|| self.hover.clone());
    }

    /// The place in its frame of the button that the tooltip is about.
    fn button_under_pointer(&self) -> Option<usize> {
        let button = match self.flyout.hover {
            Some(_) => self.hovered_flyout_button(),
            None => self.hovered_button(),
        };
        button.map(|b| b.index)
    }

    /// Starts (or stops) the hover delay before the tooltip shows.
    fn arm_tooltip(&mut self, on: bool) {
        self.tooltip_button = self.button_under_pointer();
        // SAFETY: timers on our own window.
        unsafe {
            if on {
                SetTimer(Some(self.ctl), T_TOOLTIP, TOOLTIP_MS, None);
            } else {
                let _ = KillTimer(Some(self.ctl), T_TOOLTIP);
            }
        }
    }

    /// Client coordinates of the strip as a position along the taskbar.
    fn along(&self, (x, y): (i32, i32)) -> i32 {
        if self.info.is_some_and(|i| i.vertical) {
            y
        } else {
            x
        }
    }

    fn on_mouse_move(&mut self, at: (i32, i32)) {
        if !self.tracking_mouse {
            if let Some(strip) = self.strip {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: strip,
                    dwHoverTime: 0,
                };
                // SAFETY: valid struct for our own window.
                self.tracking_mouse = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
            }
        }
        self.pointer_at = Some(at);
        let hover = match self.hit(at) {
            Some(Hit::Slot(id)) => Some(id),
            _ => None,
        };
        if hover != self.hover {
            self.set_hover(hover);
        } else if self.button_under_pointer() != self.tooltip_button {
            self.restart_tooltip();
        }
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse = false;
        // There is no capture: a release off the strip is never seen.
        self.left = None;
        self.right.clear();
        self.pointer_at = None;
        self.set_hover(None);
    }

    /// What a left press or release at client pixel `at` of the strip is on.
    fn press(&self, at: (i32, i32)) -> Press {
        match self.hit(at) {
            Some(Hit::Slot(id)) => Press::on(self.strip_button(&self.layout, &id, at)),
            _ => Press::Elsewhere,
        }
    }

    fn on_left_down(&mut self, at: (i32, i32)) {
        self.left = Some(self.press(at));
        self.refresh();
    }

    /// The left button comes up: acts when it went down on the same thing.
    fn on_left_up(&mut self, at: (i32, i32)) {
        let press = self.left.take();
        if press == Some(self.press(at)) {
            match press {
                Some(Press::Button {
                    instance_id,
                    action,
                }) => self.click_button(&instance_id, &action),
                Some(Press::Elsewhere) => self.on_left_click(at),
                Some(Press::Disabled) | None => {}
            }
        }
        self.refresh();
    }

    /// What is under the client coordinates `at` of the strip.
    fn hit(&self, at: (i32, i32)) -> Option<Hit> {
        let scale = self.info.map_or(1.0, |i| i.scale());
        layout::hit_test(&self.layout, self.along(at) as f32 / scale)
    }

    /// The strip leaves from under the pointer.
    fn forget_pointer(&mut self) {
        self.hover = None;
        self.pointer_at = None;
        self.update_pause();
        self.hide_tooltip();
    }

    fn set_hover(&mut self, hover: Option<String>) {
        if hover != self.hover {
            log::debug!("hover {hover:?}");
            self.hover = hover;
            self.update_pause();
            self.wheel_acc = 0;
            self.hide_tooltip();
            self.arm_tooltip(self.hover.is_some());
            self.refresh();
        }
    }

    /// Left click: a group steps to its next member, a single slot opens
    /// its settings, "+N" opens or closes the flyout.
    fn on_left_click(&mut self, at: (i32, i32)) {
        let Some(hit) = self.hit(at) else {
            return;
        };
        log::debug!("left click on {hit:?}");
        match left_click_action(&self.model, &self.rot, hit, &self.on_open_settings) {
            LeftClick::Done => {}
            LeftClick::Advance(id) => {
                if self.rot.advance(&id, 1, &self.model) {
                    self.refresh();
                    self.sync_tooltip();
                }
            }
            LeftClick::Overflow => self.toggle_flyout(),
        }
    }

    /// Right click: slot commands over a slot, then the app commands.
    fn context_menu(&mut self, at: (i32, i32)) -> MenuSpec {
        self.hide_tooltip();
        let target = match self.hit(at) {
            Some(Hit::Slot(id)) => shown_instance(&self.model, &self.rot, &id),
            _ => None,
        };
        context_menu_spec(target, self.update.as_deref())
    }

    /// Carries out a command picked from `spec`.
    fn on_menu(&mut self, cmd: u32, spec: &MenuSpec) {
        log::debug!("menu command {cmd}");
        let target = spec.target.as_deref();
        match cmd {
            ID_REFRESH => {
                if let (Some(s), Some(t)) = (&self.sched, target) {
                    s.refresh_now(t);
                }
            }
            ID_HIDE => {
                if let (Some(s), Some(t)) = (&self.sched, target) {
                    log::info!("hiding {t}");
                    s.set_hidden(t, true);
                }
            }
            ID_WIDGET_SETTINGS => {
                if let Some(t) = target {
                    (self.on_open_settings)(Some(t.to_string()));
                }
            }
            ID_UPDATE => (self.on_open_settings)(Some(FOCUS_UPDATE.to_string())),
            ID_OPEN_SETTINGS => (self.on_open_settings)(None),
            ID_QUIT => self.quit_app(),
            _ => {}
        }
    }

    fn on_wheel(&mut self, at: (i32, i32), delta: i16) {
        let Some(Hit::Slot(id)) = self.hit(at) else {
            return;
        };
        let steps = wheel_steps(&mut self.wheel_acc, delta);
        log::debug!("wheel {delta} on {id}: {steps} step(s)");
        if steps != 0 && self.rot.advance(&id, steps, &self.model) {
            self.refresh();
            self.sync_tooltip();
        }
    }

    /// The tooltip text and the screen rect it sits next to, for the hovered
    /// button, slot or flyout row, and whether it goes beside it instead of above.
    fn tooltip_target(&self) -> Option<(String, RECT, bool)> {
        let scale = self.info.map_or(1.0, |i| i.scale());
        if let Some(id) = self.flyout.hover.as_deref() {
            if let Some(b) = self.hovered_flyout_button() {
                let row = self.flyout.row_screen_rect(id)?;
                let area = RECT {
                    left: row.left + layout::px(b.drawn.left, scale),
                    right: row.left + layout::px(b.drawn.right, scale),
                    ..row
                };
                return Some((b.label, area, false));
            }
            let rows = layout::flyout_rows(
                &self.model,
                &self.rot,
                &[id.into()],
                self.dots,
                &self.renderer,
            );
            let text = tooltip_text(rows.first()?, &self.model, &self.updated)?;
            let r = self.flyout.row_screen_rect(id)?;
            return Some((text, r, false));
        }
        let id = self.hover.as_deref()?;
        let slot = self.layout.items.iter().find(|p| p.slot_id == id)?;
        let vertical = self.info.is_some_and(|i| i.vertical);
        // Where it starts and ends along the taskbar.
        let (text, start, end) = match self.hovered_button() {
            Some(b) if vertical => (b.label, b.drawn.top, b.drawn.bottom),
            Some(b) => (b.label, b.drawn.left, b.drawn.right),
            None => {
                let text = tooltip_text(slot, &self.model, &self.updated)?;
                (text, 0.0, slot.width_dip)
            }
        };
        let strip = self.strip?;
        let mut r = RECT::default();
        // SAFETY: our own window; valid out pointer.
        unsafe { GetWindowRect(strip, &mut r) }.ok()?;
        let strip = placement::along(&r, vertical);
        let area = RECT {
            left: strip.left + layout::px(slot.x_dip + start, scale),
            right: strip.left + layout::px(slot.x_dip + end, scale),
            ..strip
        };
        Some((text, placement::along(&area, vertical), vertical))
    }

    fn show_tooltip(&mut self) {
        let Some((text, area, beside)) = self.tooltip_target() else {
            self.hide_tooltip();
            return;
        };
        let shown = Some((text.clone(), area));
        if self.tooltip_shown == shown {
            return;
        }
        // The work area of the strip's monitor (local query, no messages).
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: valid point and out struct.
        let work = unsafe {
            let mon = MonitorFromRect(&area, MONITOR_DEFAULTTONEAREST);
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                mi.rcWork
            } else {
                RECT {
                    left: i32::MIN / 2,
                    top: i32::MIN / 2,
                    right: i32::MAX / 2,
                    bottom: i32::MAX / 2,
                }
            }
        };
        let Some(tip) = self.tooltip_window() else {
            return;
        };
        let scale = self.info.map_or(1.0, |i| i.scale());
        let mut wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let mut ti = tool_info(self.ctl);
        ti.lpszText = PWSTR(wide.as_mut_ptr());
        // SAFETY: our own tooltip on this thread; `ti` and `wide` outlive
        // the calls, and the tooltip copies the text.
        unsafe {
            let lp = LPARAM(&ti as *const TTTOOLINFOW as isize);
            SendMessageW(tip, TTM_UPDATETIPTEXTW, None, Some(lp));
            let size = SendMessageW(tip, TTM_GETBUBBLESIZE, None, Some(lp)).0;
            let (w, h) = ((size & 0xFFFF) as i32, ((size >> 16) & 0xFFFF) as i32);
            let gap = layout::px(TOOLTIP_GAP_DIP, scale);
            let move_to = |w: i32, h: i32| {
                let (x, y) = if beside {
                    tooltip_beside(area, w, h, gap, work)
                } else {
                    let cx = area.left + (area.right - area.left) / 2;
                    tooltip_pos(cx, area, w, h, gap, work)
                };
                let pos = ((y as u16 as u32) << 16) | (x as u16 as u32);
                SendMessageW(tip, TTM_TRACKPOSITION, None, Some(LPARAM(pos as isize)));
            };
            move_to(w, h);
            SendMessageW(tip, TTM_TRACKACTIVATE, Some(WPARAM(1)), Some(lp));
            // The size asked for before it shows can be far too small.
            let mut r = RECT::default();
            if GetWindowRect(tip, &mut r).is_ok() {
                move_to(r.right - r.left, r.bottom - r.top);
            }
        }
        // Without the text: it can say what is playing.
        log::debug!("tooltip shown");
        self.tooltip_shown = shown;
    }

    /// Updates a visible tooltip after the hovered slot changed content, and
    /// starts the delay for a button that is new under the pointer.
    fn sync_tooltip(&mut self) {
        let button = self.button_under_pointer();
        if self.tooltip_shown.is_some() {
            self.tooltip_button = button;
            self.show_tooltip();
        } else if button != self.tooltip_button {
            self.arm_tooltip(true);
        }
    }

    fn hide_tooltip(&mut self) {
        if self.tooltip_shown.take().is_none() {
            return;
        }
        if let Some(tip) = self.tooltip {
            let ti = tool_info(self.ctl);
            // SAFETY: our own tooltip; `ti` outlives the call.
            unsafe {
                SendMessageW(
                    tip,
                    TTM_TRACKACTIVATE,
                    Some(WPARAM(0)),
                    Some(LPARAM(&ti as *const TTTOOLINFOW as isize)),
                );
            }
        }
    }

    /// The tracking tooltip, created on first use. It is owned by the
    /// control window, so it goes away with it.
    fn tooltip_window(&mut self) -> Option<HWND> {
        // SAFETY: IsWindow accepts any handle.
        if let Some(t) = self
            .tooltip
            .filter(|t| unsafe { IsWindow(Some(*t)) }.as_bool())
        {
            return Some(t);
        }
        let scale = self.info.map_or(1.0, |i| i.scale());
        // SAFETY: creates a common-controls tooltip owned by our control
        // window, then registers one tracking tool; `ti` outlives the calls.
        unsafe {
            let tip = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                TOOLTIPS_CLASSW,
                PCWSTR::null(),
                WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX | TTS_ALWAYSTIP),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                Some(self.ctl),
                None,
                GetModuleHandleW(None).ok().map(Into::into),
                None,
            );
            let tip = match tip {
                Ok(t) => t,
                Err(e) => {
                    log::warn!("cannot create the tooltip: {e}");
                    return None;
                }
            };
            let mut empty = [0u16];
            let mut ti = tool_info(self.ctl);
            ti.lpszText = PWSTR(empty.as_mut_ptr());
            let lp = LPARAM(&ti as *const TTTOOLINFOW as isize);
            if SendMessageW(tip, TTM_ADDTOOLW, None, Some(lp)).0 == 0 {
                log::warn!("cannot register the tooltip tool");
            }
            let max_w = layout::px(TOOLTIP_MAX_WIDTH_DIP, scale);
            SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(max_w as isize)));
            self.tooltip = Some(tip);
            Some(tip)
        }
    }

    /// "Quit Perchbar": asks the app to exit, then tears the strip down.
    fn quit_app(&mut self) {
        if self.quitting {
            return;
        }
        log::info!("quit requested from the strip");
        if let Some(f) = self.on_quit.take() {
            f();
        }
        self.quit();
    }

    fn quit(&mut self) {
        if self.quitting {
            return;
        }
        self.quitting = true;
        log::info!("strip shutting down");
        self.hide_tooltip();
        self.flyout.destroy();
        // SAFETY: our own timers, hooks and windows.
        unsafe {
            for t in [T_FALLBACK, T_DEBOUNCE, T_ROTATE, T_TOOLTIP, T_ANIMATE] {
                let _ = KillTimer(Some(self.ctl), t);
            }
        }
        self.unhook();
        if self.strip_alive() {
            if let Some(s) = self.strip.take() {
                // SAFETY: our own window.
                let _ = unsafe { DestroyWindow(s) };
            }
        }
        self.strip = None;
        if let Some(sched) = self.sched.take() {
            sched.shutdown();
        }
        self.uia.shutdown();
        CTL.store(0, Ordering::Release);
        TASKBAR.store(0, Ordering::Release);
        if let Some(notice) = self.screen_notice.take() {
            // SAFETY: registered in `setup`, and taken, so undone once.
            let _ = unsafe { UnregisterPowerSettingNotification(notice) };
        }
        // SAFETY: our own window; the loop ends on WM_QUIT.
        unsafe {
            let _ = WTSUnRegisterSessionNotification(self.ctl);
            let _ = DestroyWindow(self.ctl);
            PostQuitMessage(0);
        }
    }
}

/// The room for the frame of a placed slot, by its instance id.
fn room(slot: &PlacedSlot, metrics: &Metrics) -> Option<(String, Room)> {
    let id = slot.frame.as_ref()?.instance_id.clone();
    let room = match metrics.column() {
        Some(width) => Room::Column(width),
        None => Room::Row(slot.width_dip - 2.0 * SLOT_PAD_DIP),
    };
    Some((id, room))
}

/// Whether the PC is locked after a `WM_WTSSESSION_CHANGE` with this event;
/// `None` when the event is about something else.
fn lock_change(event: u32) -> Option<bool> {
    match event {
        WTS_SESSION_LOCK => Some(true),
        WTS_SESSION_UNLOCK => Some(false),
        _ => None,
    }
}

/// Whether the screen is off, by the value Windows gives for it: 0 is off, 1
/// on and 2 dimmed.
fn is_screen_off(value: u32) -> bool {
    value == 0
}

/// Whether the screen is off after a `WM_POWERBROADCAST`; `None` when the message
/// is about something else.
///
/// # Safety
/// The parameters must be those of the message.
unsafe fn screen_change(wparam: WPARAM, lparam: LPARAM) -> Option<bool> {
    let setting = lparam.0 as *const POWERBROADCAST_SETTING;
    if wparam.0 as u32 != PBT_POWERSETTINGCHANGE || setting.is_null() {
        return None;
    }
    // SAFETY: with this wParam, lParam is such a setting, followed by as many
    // bytes of data as it says. Read byte by byte, so nothing has to be aligned.
    unsafe {
        let id = std::ptr::addr_of!((*setting).PowerSetting).read_unaligned();
        let length = std::ptr::addr_of!((*setting).DataLength).read_unaligned();
        if id != GUID_SESSION_DISPLAY_STATUS || (length as usize) < std::mem::size_of::<u32>() {
            return None;
        }
        let data = std::ptr::addr_of!((*setting).Data).cast::<u32>();
        Some(is_screen_off(data.read_unaligned()))
    }
}

/// Asks Windows whether the PC is locked; no when it does not know.
fn session_locked() -> bool {
    let mut info = PWSTR::null();
    let mut size = 0;
    // SAFETY: valid out pointers. On success `info` holds `size` bytes, which
    // are read only when they are a whole WTSINFOEXW, and freed once.
    unsafe {
        let asked = WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut info,
            &mut size,
        );
        if let Err(e) = asked {
            log::warn!("cannot ask whether the PC is locked: {e}");
            return false;
        }
        let whole = size as usize >= std::mem::size_of::<WTSINFOEXW>();
        let locked = whole && {
            let info = info.0.cast::<WTSINFOEXW>().read_unaligned();
            info.Level == 1
                && info.Data.WTSInfoExLevel1.SessionFlags as u32 == WTS_SESSIONSTATE_LOCK
        };
        WTSFreeMemory(info.0.cast());
        locked
    }
}

/// Whether "Animation effects" is on in the Windows settings.
fn animation_effects() -> bool {
    let mut on = BOOL(1);
    // SAFETY: a local query; the out pointer is valid for the call.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(std::ptr::from_mut(&mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if let Err(e) = read {
        log::warn!("cannot read the animation effects setting: {e}");
    }
    on.as_bool()
}

/// What moves by itself in the placed slots, for a render key.
fn moving<'a>(
    slots: impl IntoIterator<Item = &'a PlacedSlot>,
    model: &StripModel,
    moment: &Moment,
    scale: f32,
    m: &dyn Measure,
) -> Vec<(String, Vec<i32>)> {
    let shown = slots.into_iter().filter_map(|slot| {
        let fr = slot.frame.as_ref()?;
        let (out, _) = output_for(model, &fr.instance_id)?;
        let frame = out.frames.get(fr.frame_index)?;
        let pixels = moment.pixels(&fr.instance_id, frame, scale, m);
        (!pixels.is_empty()).then(|| (fr.instance_id.clone(), pixels))
    });
    shown.collect()
}

/// The entries of a rotation index, sorted, for a render key.
fn sorted(index: &HashMap<String, usize>) -> Vec<(String, usize)> {
    let mut v: Vec<(String, usize)> = index.iter().map(|(k, v)| (k.clone(), *v)).collect();
    v.sort();
    v
}

/// Copies the premultiplied bitmap into a DIB and hands it to the layered
/// window, moving it to `at` (screen pixels) when given.
fn present(hwnd: HWND, bmp: &Bitmap, at: Option<POINT>) -> windows::core::Result<()> {
    let len = (bmp.width as usize) * (bmp.height as usize) * 4;
    if bmp.pixels.len() != len {
        return Err(windows::core::Error::empty());
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bmp.width,
            biHeight: -bmp.height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: the section holds `len` bytes and is released on every path.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err(windows::core::Error::from_thread());
        }
        let mut bits = std::ptr::null_mut();
        let section = match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(s) if !bits.is_null() => s,
            Ok(s) => {
                let _ = DeleteObject(s.into());
                let _ = DeleteDC(dc);
                return Err(windows::core::Error::from_thread());
            }
            Err(e) => {
                let _ = DeleteDC(dc);
                return Err(e);
            }
        };
        std::ptr::copy_nonoverlapping(bmp.pixels.as_ptr(), bits.cast::<u8>(), len);
        let old = SelectObject(dc, section.into());
        let size = SIZE {
            cx: bmp.width,
            cy: bmp.height,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let r = windows::Win32::UI::WindowsAndMessaging::UpdateLayeredWindow(
            hwnd,
            None,
            at.as_ref().map(std::ptr::from_ref),
            Some(&size),
            Some(dc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(dc, old);
        let _ = DeleteObject(section.into());
        let _ = DeleteDC(dc);
        r
    }
}

/// The one tracking tool of our tooltip, identified by (owner, 1).
fn tool_info(owner: HWND) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_TRACK | TTF_ABSOLUTE,
        hwnd: owner,
        uId: 1,
        ..Default::default()
    }
}

/// Shows a popup menu at the cursor and returns the picked id (0: none).
/// Uses the tray-menu pattern: our hidden top-level window owns the menu
/// and is made foreground first, so clicking elsewhere dismisses it.
fn track_menu(owner: HWND, items: &[MenuItem]) -> u32 {
    // SAFETY: a menu we create and destroy here; strings outlive AppendMenuW,
    // which copies them.
    unsafe {
        let menu = match CreatePopupMenu() {
            Ok(m) => m,
            Err(e) => {
                log::warn!("cannot create a menu: {e}");
                return 0;
            }
        };
        for item in items {
            let r = match item {
                MenuItem::Command(id, label) => {
                    let wide: Vec<u16> = menu_label(label).encode_utf16().chain(Some(0)).collect();
                    AppendMenuW(menu, MF_STRING, *id as usize, PCWSTR(wide.as_ptr()))
                }
                MenuItem::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
            };
            if let Err(e) = r {
                log::debug!("cannot add a menu item: {e}");
            }
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(owner);
        let flags =
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN;
        let picked = TrackPopupMenuEx(menu, flags.0, pt.x, pt.y, owner, None).0;
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        u32::try_from(picked).unwrap_or(0)
    }
}

/// Where a `w` x `h` tooltip goes: centered on `cx`, `gap` above the strip,
/// or below it when that would leave the work area, and kept inside the
/// work area horizontally.
fn tooltip_pos(cx: i32, strip: RECT, w: i32, h: i32, gap: i32, work: RECT) -> (i32, i32) {
    let x = (cx - w / 2).min(work.right - w).max(work.left);
    let above = strip.top - gap - h;
    let y = if above >= work.top {
        above
    } else {
        strip.bottom + gap
    };
    (x, y)
}

/// Where a `w` x `h` tooltip goes for a slot on a vertical taskbar: `gap`
/// beside it, on the side of the middle of the screen, and kept inside the
/// work area vertically.
fn tooltip_beside(slot: RECT, w: i32, h: i32, gap: i32, work: RECT) -> (i32, i32) {
    let cy = slot.top + (slot.bottom - slot.top) / 2;
    let y = (cy - h / 2).min(work.bottom - h).max(work.top);
    let x = if slot.left - work.left < work.right - slot.right {
        slot.right + gap
    } else {
        slot.left - gap - w
    };
    (x, y)
}

/// A slot's current state for one instance, wherever it sits in the model.
fn instance_state<'a>(model: &'a StripModel, id: &str) -> Option<&'a SlotState> {
    model.slots.iter().find_map(|slot| match &slot.kind {
        SlotKind::Single {
            instance_id, state, ..
        } => (instance_id == id).then_some(state),
        SlotKind::Group { members, .. } => members
            .iter()
            .find(|m| m.instance_id == id)
            .map(|m| &m.state),
    })
}

/// Every (instance id, state) in the model.
fn instances(model: &StripModel) -> impl Iterator<Item = (&String, &PathBuf, &SlotState)> {
    model.slots.iter().flat_map(|slot| {
        let v: Vec<_> = match &slot.kind {
            SlotKind::Single {
                instance_id,
                widget_dir,
                state,
                ..
            } => vec![(instance_id, widget_dir.as_ref(), state)],
            SlotKind::Group { members, .. } => members
                .iter()
                .map(|m| (&m.instance_id, m.widget_dir.as_ref(), &m.state))
                .collect(),
        };
        v
    })
}

/// The tooltip for a placed slot: the error message for an error slot, the
/// shown frame's tooltip, and for a stale slot that tooltip plus when the
/// output last changed.
fn tooltip_text(
    slot: &PlacedSlot,
    model: &StripModel,
    updated: &HashMap<String, DateTime<Local>>,
) -> Option<String> {
    if let Some(e) = &slot.error {
        return Some(e.clone());
    }
    let fr = slot.frame.as_ref()?;
    let tip = match instance_state(model, &fr.instance_id)? {
        SlotState::Ok(o) | SlotState::Stale(o) => o.frames.get(fr.frame_index)?.tooltip.clone(),
        _ => None,
    }
    .filter(|t| !t.is_empty());
    if !slot.stale {
        return tip;
    }
    let since = match updated.get(&fr.instance_id) {
        Some(t) => format!("Not updated since {}", t.format("%H:%M")),
        None => "Not updated recently".to_string(),
    };
    Some(match tip {
        Some(t) => format!("{t}\n{since}"),
        None => since,
    })
}

/// Records `now` for each instance whose good output is new in `new`, and
/// forgets instances that are gone. Stale states keep their time.
fn note_updates(
    old: &StripModel,
    new: &StripModel,
    now: DateTime<Local>,
    updated: &mut HashMap<String, DateTime<Local>>,
) {
    let mut present: Vec<&str> = Vec::new();
    for (id, _, state) in instances(new) {
        present.push(id);
        if let SlotState::Ok(o) = state {
            let same = matches!(instance_state(old, id), Some(SlotState::Ok(p)) if p == o);
            if !same || !updated.contains_key(id) {
                updated.insert(id.clone(), now);
            }
        }
    }
    updated.retain(|k, _| present.contains(&k.as_str()));
}

/// What is left to do after [`left_click_action`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum LeftClick {
    /// Nothing more on the strip.
    Done,
    /// Step this group to its next member.
    Advance(String),
    /// Open or close the "+N" flyout.
    Overflow,
}

/// A left click on `hit`: a group with several members advances, any other
/// slot opens settings on the instance it shows, "+N" toggles the flyout.
fn left_click_action(
    model: &StripModel,
    rot: &RotationState,
    hit: Hit,
    open_settings: &dyn Fn(Option<String>),
) -> LeftClick {
    match hit {
        Hit::Slot(id) if is_multi_member_group(model, &id) => LeftClick::Advance(id),
        Hit::Slot(id) => {
            if let Some(inst) = shown_instance(model, rot, &id) {
                open_settings(Some(inst));
            }
            LeftClick::Done
        }
        Hit::Overflow => LeftClick::Overflow,
    }
}

/// The right-click menu: the widget's commands when the click was on one
/// (`target`), then the app's, first of all the newer version (`update`).
fn context_menu_spec(target: Option<String>, update: Option<&str>) -> MenuSpec {
    let mut spec = MenuSpec::default();
    if target.is_some() {
        spec.items.extend([
            MenuItem::Command(ID_REFRESH, "Refresh now".into()),
            MenuItem::Command(ID_WIDGET_SETTINGS, "Widget settings".into()),
            MenuItem::Command(ID_HIDE, "Hide this widget".into()),
            MenuItem::Separator,
        ]);
    }
    if let Some(version) = update {
        let label = format!("Update to {}...", short_version(version));
        spec.items.push(MenuItem::Command(ID_UPDATE, label));
    }
    spec.items.extend([
        MenuItem::Command(ID_OPEN_SETTINGS, "Open Perchbar settings".into()),
        MenuItem::Separator,
        MenuItem::Command(ID_QUIT, "Quit Perchbar".into()),
    ]);
    spec.target = target;
    spec
}

/// The flyout's state after a click on "+N": it opens when closed, closes
/// when open, and stays closed when the click itself just closed it by
/// taking the focus away (`recently_deactivated`).
fn plus_n_toggle(open: bool, recently_deactivated: bool) -> bool {
    !open && !recently_deactivated
}

/// Menu text with `&` doubled, so it is not read as a mnemonic marker.
fn menu_label(s: &str) -> String {
    s.replace('&', "&&")
}

/// The instance a slot is showing: the instance itself, or the group's
/// current member.
fn shown_instance(model: &StripModel, rot: &RotationState, slot_id: &str) -> Option<String> {
    let slot = model.slots.iter().find(|s| s.id == slot_id)?;
    match &slot.kind {
        SlotKind::Single { instance_id, .. } => Some(instance_id.clone()),
        SlotKind::Group { members, .. } if !members.is_empty() => {
            let idx = rot.group_index.get(slot_id).copied().unwrap_or(0) % members.len();
            Some(members[idx].instance_id.clone())
        }
        SlotKind::Group { .. } => None,
    }
}

fn is_multi_member_group(model: &StripModel, slot_id: &str) -> bool {
    model.slots.iter().any(|s| {
        s.id == slot_id && matches!(&s.kind, SlotKind::Group { members, .. } if members.len() > 1)
    })
}

/// Adds a wheel delta and returns whole steps to move: rolling away from
/// the user (positive) goes back, towards the user goes forward.
fn wheel_steps(acc: &mut i32, delta: i16) -> i32 {
    *acc += i32::from(delta);
    let notches = *acc / WHEEL_DELTA;
    *acc -= notches * WHEEL_DELTA;
    -notches
}

fn post_to_ctl(msg: u32) {
    post_to_ctl_with(msg, WPARAM(0));
}

fn post_to_ctl_with(msg: u32, wparam: WPARAM) {
    let ctl = CTL.load(Ordering::Acquire);
    if ctl != 0 {
        // SAFETY: posting is safe for any handle.
        unsafe {
            let _ = PostMessageW(Some(HWND(ctl as _)), msg, wparam, LPARAM(0));
        }
    }
}

/// Signed client coordinates from a mouse message's lParam.
fn lparam_point(lparam: LPARAM) -> (i32, i32) {
    (lparam_x(lparam), lparam_y(lparam))
}

/// Signed client x from a mouse message's lParam.
fn lparam_x(lparam: LPARAM) -> i32 {
    i32::from(lparam.0 as u16 as i16)
}

/// Shows a menu built under the state, then applies the pick under it again.
/// The state is free while the menu's modal loop runs. The menu belongs to
/// `owner`, or to the control window.
fn run_menu(spec: Option<MenuSpec>, owner: Option<HWND>) {
    let Some(spec) = spec.filter(|s| !s.items.is_empty()) else {
        return;
    };
    let ctl = CTL.load(Ordering::Acquire);
    if ctl == 0 {
        return;
    }
    let cmd = track_menu(owner.unwrap_or(HWND(ctl as _)), &spec.items);
    if cmd != 0 {
        with_state(|s| s.on_menu(cmd, &spec));
    }
}

unsafe extern "system" fn win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let taskbar = TASKBAR.load(Ordering::Acquire);
    let relevant = is_taskbar_event(id_object, hwnd.0 as isize, taskbar, |parent, child| {
        // SAFETY: IsChild accepts any handles.
        unsafe { IsChild(HWND(parent as _), HWND(child as _)) }.as_bool()
    });
    if !relevant {
        return;
    }
    log::trace!(
        "win event {event:#x} hwnd {:?} object {id_object} child {id_child}",
        hwnd.0
    );
    post_to_ctl(WM_APP_TICK);
}

/// The processes to take window events from: Explorer first, then the other
/// widgets' owners, sorted and without duplicates.
fn hook_pids(explorer: u32, neighbours: impl Iterator<Item = u32>) -> Vec<u32> {
    let mut others: Vec<u32> = neighbours.collect();
    others.sort_unstable();
    others.dedup();
    let mut pids = vec![explorer];
    pids.append(&mut others);
    pids
}

/// Keeps only window-level events on the taskbar or one of its descendants.
/// Explorer also hosts File Explorer windows and the desktop, whose moves
/// say nothing about the taskbar; the cursor and caret are not windows.
fn is_taskbar_event(
    id_object: i32,
    hwnd: isize,
    taskbar: isize,
    is_child: impl Fn(isize, isize) -> bool,
) -> bool {
    taskbar != 0
        && hwnd != 0
        && (id_object == OBJID_WINDOW.0 || id_object == OBJID_CLIENT.0)
        && (hwnd == taskbar || is_child(taskbar, hwnd))
}

/// True when a WM_SETTINGCHANGE names the color scheme.
///
/// # Safety
/// `lparam` must be the message's lParam: null or a NUL-terminated string.
unsafe fn is_color_set_change(lparam: LPARAM) -> bool {
    let p = PCWSTR(lparam.0 as *const u16);
    // SAFETY: guaranteed by the caller.
    !p.is_null() && unsafe { p.to_string() }.is_ok_and(|s| s == "ImmersiveColorSet")
}

unsafe extern "system" fn ctl_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_EVENTS => {
            if with_state(State::drain).is_none() {
                // Busy: try again from the loop.
                post_to_ctl(WM_APP_EVENTS);
            }
            LRESULT(0)
        }
        WM_APP_TICK | WM_DPICHANGED => {
            with_state(State::schedule_tick);
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                T_DEBOUNCE => {
                    // SAFETY: our own timer.
                    let _ = unsafe { KillTimer(Some(hwnd), T_DEBOUNCE) };
                    with_state(|s| {
                        s.debounce_pending = false;
                        s.tick(Search::IfRowChanged);
                    });
                }
                T_FALLBACK => {
                    // A full search here picks up app buttons that grew the
                    // XAML row without any window event within FALLBACK_MS.
                    with_state(|s| {
                        s.check_lock();
                        s.reload_theme();
                        s.tick(Search::Always);
                    });
                }
                T_ROTATE => {
                    with_state(State::rotate);
                }
                T_ANIMATE => {
                    with_state(|s| s.animate_at(Instant::now()));
                }
                T_TOOLTIP => {
                    // SAFETY: our own timer.
                    let _ = unsafe { KillTimer(Some(hwnd), T_TOOLTIP) };
                    with_state(State::show_tooltip);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND if (wparam.0 & 0xFFFF) as u32 == ID_QUIT => {
            if with_state(State::quit_app).is_none() {
                post_to_ctl_with(WM_COMMAND, wparam);
            }
            LRESULT(0)
        }
        WM_COMMAND if settings_view((wparam.0 & 0xFFFF) as u32).is_some() => {
            let view = settings_view((wparam.0 & 0xFFFF) as u32).flatten();
            let focus = view.map(|v| v.focus().to_string());
            if with_state(|s| (s.on_open_settings)(focus)).is_none() {
                post_to_ctl_with(WM_COMMAND, wparam);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // SAFETY: lParam of WM_SETTINGCHANGE is null or a string.
            let color = unsafe { is_color_set_change(lparam) };
            with_state(|s| {
                if color {
                    s.reload_theme();
                }
                s.reload_animation_effects();
                s.schedule_tick();
            });
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE => {
            if let Some(locked) = lock_change(wparam.0 as u32) {
                if with_state(|s| s.set_locked(locked)).is_none() {
                    post_to_ctl_with(WM_WTSSESSION_CHANGE, wparam);
                }
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            // SAFETY: the parameters of this message.
            if let Some(off) = unsafe { screen_change(wparam, lparam) } {
                // Posted: this message can arrive in the middle of other work.
                post_to_ctl_with(WM_APP_SCREEN, WPARAM(off.into()));
            }
            LRESULT(1)
        }
        WM_APP_SCREEN => {
            if with_state(|s| s.set_screen_off(wparam.0 != 0)).is_none() {
                post_to_ctl_with(WM_APP_SCREEN, wparam);
            }
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Acquire) => {
            log::info!("taskbar recreated");
            with_state(|s| s.tick(Search::Always));
            LRESULT(0)
        }
        WM_APP_BUTTONS => {
            if with_state(State::on_buttons).is_none() {
                // Busy: try again from the loop.
                post_to_ctl(WM_APP_BUTTONS);
            }
            LRESULT(0)
        }
        WM_APP_ICONS => {
            if with_state(State::on_icons).is_none() {
                // Busy: try again from the loop.
                post_to_ctl(WM_APP_ICONS);
            }
            LRESULT(0)
        }
        WM_APP_FLYOUT_FOCUS => {
            if with_state(State::on_flyout_focus_lost).is_none() {
                // Busy: try again from the loop.
                post_to_ctl(WM_APP_FLYOUT_FOCUS);
            }
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn strip_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // The touch and pen version of WM_MOUSEACTIVATE: DefWindowProc asks
        // the parent (Explorer) the same way.
        WM_POINTERACTIVATE => LRESULT(PA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            with_state(|s| s.on_mouse_move(lparam_point(lparam)));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_state(State::on_mouse_leave);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            with_state(|s| s.on_left_down(lparam_point(lparam)));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            with_state(|s| s.on_left_up(lparam_point(lparam)));
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            with_state(|s| s.right.down());
            LRESULT(0)
        }
        // Handled here so DefWindowProc does not turn it into WM_CONTEXTMENU,
        // which a child window forwards to Explorer with SendMessage.
        WM_RBUTTONUP => {
            let at = lparam_point(lparam);
            let menu = with_state(|s| s.right.up().then(|| s.context_menu(at)));
            run_menu(menu.flatten(), None);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // Screen coordinates; the high word of wParam is the delta.
            let mut pt = POINT {
                x: lparam_x(lparam),
                y: i32::from((lparam.0 >> 16) as u16 as i16),
            };
            let delta = (wparam.0 >> 16) as u16 as i16;
            // SAFETY: our own window; valid pointer.
            if unsafe { ScreenToClient(hwnd, &mut pt) }.as_bool() {
                with_state(|s| s.on_wheel((pt.x, pt.y), delta));
            }
            LRESULT(0)
        }
        // For a child window, DefWindowProc passes each of these to the
        // parent (Explorer) with SendMessage, directly or by turning them
        // into one that it passes on (X buttons become WM_APPCOMMAND, a
        // right click or Shift+F10 becomes WM_CONTEXTMENU, keys can become
        // WM_SYSCOMMAND or WM_HELP). The strip must never block on Explorer.
        // The X button and app command messages want TRUE when handled.
        WM_MOUSEHWHEEL | WM_CONTEXTMENU | WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP
        | WM_CHAR | WM_SYSCHAR | WM_SYSCOMMAND | WM_CHANGEUISTATE => LRESULT(0),
        WM_GESTURE => {
            // Handling it means closing its handle, which DefWindowProc would
            // otherwise do after bubbling the message up to Explorer.
            // SAFETY: lParam of WM_GESTURE is the gesture info handle.
            let _ = unsafe { CloseGestureInfoHandle(HGESTUREINFO(lparam.0 as _)) };
            LRESULT(0)
        }
        WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK | WM_NCXBUTTONDOWN | WM_NCXBUTTONUP
        | WM_NCXBUTTONDBLCLK | WM_APPCOMMAND | WM_HELP => LRESULT(1),
        WM_SETCURSOR => {
            // SAFETY: a shared system cursor.
            unsafe {
                if let Ok(c) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(Some(c));
                }
            }
            LRESULT(1)
        }
        WM_DPICHANGED_AFTERPARENT => {
            post_to_ctl(WM_APP_TICK);
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Signed client y from a mouse message's lParam.
fn lparam_y(lparam: LPARAM) -> i32 {
    i32::from((lparam.0 >> 16) as u16 as i16)
}

/// The flyout's window procedure. It is a top-level window of ours, so
/// default handling never reaches Explorer.
unsafe extern "system" fn flyout_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                // Decided from the loop: this may arrive while the state is
                // in use, for example while the flyout is being hidden.
                post_to_ctl(WM_APP_FLYOUT_FOCUS);
            }
            // SAFETY: default handling (sets the keyboard focus).
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_KEYDOWN if wparam.0 == usize::from(VK_ESCAPE.0) => {
            with_state(|s| s.close_flyout(false));
            LRESULT(0)
        }
        // Alt+F4: close (hide) it; the window is reused.
        WM_CLOSE => {
            with_state(|s| s.close_flyout(false));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = (lparam_x(lparam), lparam_y(lparam));
            with_state(|s| s.on_flyout_mouse_move(x, y));
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_state(State::on_flyout_mouse_leave);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            with_state(|s| s.on_flyout_left_down(lparam_point(lparam)));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            with_state(|s| s.on_flyout_left_up(lparam_point(lparam)));
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            with_state(|s| s.flyout.right.down());
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = (lparam_x(lparam), lparam_y(lparam));
            let menu = with_state(|s| s.flyout.right.up().then(|| s.flyout_context_menu(x, y)));
            // Owned by the flyout, which keeps the focus while it shows.
            run_menu(menu.flatten(), Some(hwnd));
            LRESULT(0)
        }
        WM_CONTEXTMENU => LRESULT(0),
        WM_MOUSEWHEEL => {
            // Screen coordinates; the high word of wParam is the delta.
            let mut pt = POINT {
                x: lparam_x(lparam),
                y: lparam_y(lparam),
            };
            let delta = (wparam.0 >> 16) as u16 as i16;
            // SAFETY: our own window; valid pointer.
            if unsafe { ScreenToClient(hwnd, &mut pt) }.as_bool() {
                with_state(|s| s.on_flyout_wheel(pt.x, pt.y, delta));
            }
            LRESULT(0)
        }
        // Moving to another monitor: keep our size; the next tick redraws
        // at the taskbar's scale.
        WM_DPICHANGED => {
            post_to_ctl(WM_APP_TICK);
            LRESULT(0)
        }
        // SAFETY: default handling.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::{Block, Color, Frame, Output, TextSize};
    use crate::strip::layout::{FrameRef, PlacedSlot};
    use crate::strip::model::{Member, Slot, SlotKind, SlotState};
    use crate::strip::placement::Side;
    use crate::strip::uia::ButtonResult;
    use chrono::TimeZone;
    use std::path::PathBuf;

    fn text(s: &str) -> Block {
        Block::Text {
            value: s.into(),
            color: Color::Default,
            size: TextSize::Normal,
            width: None,
            scroll: false,
            action: None,
            label: None,
            disabled: false,
        }
    }

    fn out(frames: &[(&str, Option<&str>)]) -> Output {
        Output {
            frames: frames
                .iter()
                .map(|(t, tip)| Frame {
                    blocks: vec![text(t)],
                    tooltip: tip.map(String::from),
                    key: None,
                })
                .collect(),
            rotate: None,
            key: None,
            hide: None,
        }
    }

    fn dir(name: &str) -> Arc<PathBuf> {
        Arc::new(PathBuf::from(name))
    }

    fn single(id: &str, widget: &str, state: SlotState) -> Slot {
        Slot {
            id: id.into(),
            kind: SlotKind::Single {
                instance_id: id.into(),
                widget_dir: dir(widget),
                state,
                max_width: None,
            },
        }
    }

    fn group(id: &str, members: Vec<(&str, SlotState)>) -> Slot {
        Slot {
            id: id.into(),
            kind: SlotKind::Group {
                interval: 5,
                members: members
                    .into_iter()
                    .map(|(m, state)| Member {
                        instance_id: m.into(),
                        widget_dir: dir(m),
                        state,
                    })
                    .collect(),
            },
        }
    }

    fn model(slots: Vec<Slot>) -> StripModel {
        StripModel {
            slots,
            generation: 1,
            ran_at: Default::default(),
        }
    }

    fn placed(id: &str, instance: Option<(&str, usize)>) -> PlacedSlot {
        PlacedSlot {
            slot_id: id.into(),
            x_dip: 0.0,
            width_dip: 50.0,
            frame: instance.map(|(i, f)| FrameRef {
                instance_id: i.into(),
                widget_dir: dir(i),
                frame_index: f,
            }),
            dots: false,
            stale: false,
            error: None,
        }
    }

    fn at(h: u32, m: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 11, 12, h, m, 0).unwrap()
    }

    #[test]
    fn hook_pids_are_stable_and_unique() {
        assert_eq!(hook_pids(20, [].into_iter()), [20]);
        assert_eq!(hook_pids(20, [40, 30, 40].into_iter()), [20, 30, 40]);
    }

    #[test]
    fn tooltip_shows_the_shown_frames_tooltip() {
        let m = model(vec![single(
            "a",
            "w",
            SlotState::Ok(out(&[("x", Some("first")), ("y", Some("second"))])),
        )]);
        let none = HashMap::new();
        assert_eq!(
            tooltip_text(&placed("a", Some(("a", 1))), &m, &none).as_deref(),
            Some("second")
        );
        let m = model(vec![single("a", "w", SlotState::Ok(out(&[("x", None)])))]);
        assert_eq!(tooltip_text(&placed("a", Some(("a", 0))), &m, &none), None);
    }

    #[test]
    fn tooltip_shows_the_error_message() {
        let m = model(vec![single(
            "a",
            "w",
            SlotState::Error {
                message: "boom".into(),
                last: None,
            },
        )]);
        let mut p = placed("a", None);
        p.error = Some("boom".into());
        assert_eq!(
            tooltip_text(&p, &m, &HashMap::new()).as_deref(),
            Some("boom")
        );
    }

    #[test]
    fn tooltip_of_a_stale_slot_says_since_when() {
        let m = model(vec![single(
            "a",
            "w",
            SlotState::Stale(out(&[("x", Some("BTC $67,120"))])),
        )]);
        let mut p = placed("a", Some(("a", 0)));
        p.stale = true;
        let mut seen = HashMap::new();
        seen.insert("a".to_string(), at(14, 5));
        assert_eq!(
            tooltip_text(&p, &m, &seen).as_deref(),
            Some("BTC $67,120\nNot updated since 14:05")
        );
        let m = model(vec![single(
            "a",
            "w",
            SlotState::Stale(out(&[("x", None)])),
        )]);
        assert_eq!(
            tooltip_text(&p, &m, &seen).as_deref(),
            Some("Not updated since 14:05")
        );
        assert_eq!(
            tooltip_text(&p, &m, &HashMap::new()).as_deref(),
            Some("Not updated recently")
        );
    }

    #[test]
    fn updates_are_timed_when_output_changes() {
        let ok = |t: &str| SlotState::Ok(out(&[(t, None)]));
        let m1 = model(vec![
            single("a", "w", ok("1")),
            single("b", "w", SlotState::Loading),
        ]);
        let mut seen = HashMap::new();
        note_updates(&StripModel::default(), &m1, at(10, 0), &mut seen);
        assert_eq!(seen.get("a"), Some(&at(10, 0)));
        assert!(!seen.contains_key("b"));

        // Same output again: the time stays; going stale keeps it too.
        let m2 = model(vec![
            single("a", "w", ok("1")),
            group("g", vec![("b", ok("2"))]),
        ]);
        note_updates(&m1, &m2, at(10, 5), &mut seen);
        assert_eq!(seen.get("a"), Some(&at(10, 0)));
        assert_eq!(seen.get("b"), Some(&at(10, 5)));
        let m3 = model(vec![
            single("a", "w", SlotState::Stale(out(&[("1", None)]))),
            group("g", vec![("b", ok("3"))]),
        ]);
        note_updates(&m2, &m3, at(10, 9), &mut seen);
        assert_eq!(seen.get("a"), Some(&at(10, 0)));
        assert_eq!(seen.get("b"), Some(&at(10, 9)));

        // Gone instances are forgotten.
        note_updates(&m3, &model(vec![]), at(11, 0), &mut seen);
        assert!(seen.is_empty());
    }

    #[test]
    fn menu_labels_escape_ampersands() {
        assert_eq!(menu_label("Pairs: A & B"), "Pairs: A && B");
        assert_eq!(menu_label("plain"), "plain");
    }

    #[test]
    fn shown_instance_follows_the_group_index() {
        let m = model(vec![
            single("s", "w", SlotState::Loading),
            group(
                "g",
                vec![("a", SlotState::Loading), ("b", SlotState::Loading)],
            ),
        ]);
        let mut rot = RotationState::default();
        assert_eq!(shown_instance(&m, &rot, "s").as_deref(), Some("s"));
        assert_eq!(shown_instance(&m, &rot, "g").as_deref(), Some("a"));
        rot.group_index.insert("g".into(), 3);
        assert_eq!(shown_instance(&m, &rot, "g").as_deref(), Some("b"));
        assert_eq!(shown_instance(&m, &rot, "missing"), None);
        assert!(is_multi_member_group(&m, "g"));
        assert!(!is_multi_member_group(&m, "s"));
    }

    #[test]
    fn wheel_notches_step_backwards_when_rolled_up() {
        let mut acc = 0;
        assert_eq!(wheel_steps(&mut acc, 120), -1);
        assert_eq!(wheel_steps(&mut acc, -240), 2);
        // Touchpads send small deltas that add up.
        assert_eq!(wheel_steps(&mut acc, -60), 0);
        assert_eq!(wheel_steps(&mut acc, -60), 1);
        assert_eq!(acc, 0);
        assert_eq!(wheel_steps(&mut acc, 30), 0);
        assert_eq!(acc, 30);
    }

    #[test]
    fn a_right_click_counts_only_after_a_down_on_the_strip() {
        let mut b = ButtonLatch::default();
        // Pressed elsewhere, released over the strip.
        assert!(!b.up());
        b.down();
        assert!(b.up());
        assert!(!b.up());
        // Pressed here, dragged off (leave), released back over the strip.
        b.down();
        b.clear();
        assert!(!b.up());
    }

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn tooltip_sits_above_the_strip_inside_the_work_area() {
        // Bottom taskbar: the work area ends where the strip starts.
        let work = rect(0, 0, 2560, 1552);
        let strip = rect(2136, 1552, 2293, 1600);
        assert_eq!(
            tooltip_pos(2200, strip, 100, 30, 6, work),
            (2150, 1552 - 6 - 30)
        );
        // Clamped to the right and left edges of the work area.
        assert_eq!(tooltip_pos(2540, strip, 100, 30, 6, work).0, 2460);
        assert_eq!(tooltip_pos(10, strip, 100, 30, 6, work).0, 0);
    }

    #[test]
    fn tooltip_sits_beside_a_vertical_taskbar() {
        let work = rect(72, 0, 2880, 1800);
        let slot = rect(0, 1000, 72, 1060);
        assert_eq!(tooltip_beside(slot, 100, 30, 6, work), (78, 1015));
        let work = rect(0, 0, 2808, 1800);
        let slot = rect(2808, 3, 2880, 23);
        // Kept below the top of the screen.
        assert_eq!(tooltip_beside(slot, 100, 30, 6, work), (2702, 0));
    }

    #[test]
    fn tooltip_flips_below_when_there_is_no_room_above() {
        // Top taskbar: the work area starts below the strip.
        let work = rect(0, 48, 1920, 1080);
        let strip = rect(1500, 0, 1600, 48);
        assert_eq!(tooltip_pos(1550, strip, 100, 30, 6, work), (1500, 48 + 6));
        // A secondary monitor left of the primary one has negative x.
        let work = rect(-1920, 0, 0, 1040);
        let strip = rect(-500, 1040, -400, 1080);
        assert_eq!(tooltip_pos(-450, strip, 100, 30, 6, work), (-500, 1004));
    }

    fn labels(spec: &MenuSpec) -> Vec<&str> {
        spec.items
            .iter()
            .map(|i| match i {
                MenuItem::Command(_, label) => label.as_str(),
                MenuItem::Separator => "-",
            })
            .collect()
    }

    #[test]
    fn menu_for_single_slot() {
        let spec = context_menu_spec(Some("a".into()), None);
        assert_eq!(
            labels(&spec),
            [
                "Refresh now",
                "Widget settings",
                "Hide this widget",
                "-",
                "Open Perchbar settings",
                "-",
                "Quit Perchbar"
            ]
        );
        assert_eq!(spec.target.as_deref(), Some("a"));
    }

    #[test]
    fn menu_for_empty_area() {
        let spec = context_menu_spec(None, None);
        assert_eq!(
            labels(&spec),
            ["Open Perchbar settings", "-", "Quit Perchbar"]
        );
        assert_eq!(spec.target, None);
    }

    #[test]
    fn menu_with_an_update() {
        assert_eq!(
            labels(&context_menu_spec(None, Some("0.5.0"))),
            [
                "Update to 0.5.0...",
                "Open Perchbar settings",
                "-",
                "Quit Perchbar"
            ]
        );
    }

    #[test]
    fn an_update_comes_after_the_commands_of_the_widget() {
        assert_eq!(
            labels(&context_menu_spec(Some("a".into()), Some("0.5.0"))),
            [
                "Refresh now",
                "Widget settings",
                "Hide this widget",
                "-",
                "Update to 0.5.0...",
                "Open Perchbar settings",
                "-",
                "Quit Perchbar"
            ]
        );
    }

    #[test]
    fn a_long_version_is_cut_in_the_menu() {
        let long = format!("0.5.0-{}", "x".repeat(500));
        let spec = context_menu_spec(None, Some(&long));
        let expected = format!("Update to 0.5.0-{}…...", "x".repeat(25));
        assert_eq!(labels(&spec)[0], expected);
    }

    #[test]
    fn left_click_single_opens_settings() {
        let m = model(vec![
            single("a", "w", SlotState::Loading),
            group(
                "g",
                vec![("x", SlotState::Loading), ("y", SlotState::Loading)],
            ),
        ]);
        let rot = RotationState::default();
        let opened = RefCell::new(Vec::new());
        let open = |id: Option<String>| opened.borrow_mut().push(id);

        let action = left_click_action(&m, &rot, Hit::Slot("a".into()), &open);
        assert_eq!(action, LeftClick::Done, "no refresh, no dim");
        assert_eq!(*opened.borrow(), [Some("a".to_string())]);

        // A group still steps to its next member.
        let action = left_click_action(&m, &rot, Hit::Slot("g".into()), &open);
        assert_eq!(action, LeftClick::Advance("g".into()));
        assert_eq!(
            left_click_action(&m, &rot, Hit::Overflow, &open),
            LeftClick::Overflow
        );
        assert_eq!(opened.borrow().len(), 1);
    }

    #[test]
    fn plus_n_click_toggles_flyout() {
        // Closed: a click opens it; open: a click closes it.
        assert!(plus_n_toggle(false, false));
        assert!(!plus_n_toggle(true, false));
        // The click that just closed it by taking the focus away does not
        // open it again.
        assert!(!plus_n_toggle(false, true));
    }

    const TASKBAR_HWND: isize = 100;
    const BRIDGE: isize = 101;
    const FOLDER_WINDOW: isize = 500;

    fn is_child(parent: isize, child: isize) -> bool {
        parent == TASKBAR_HWND && child == BRIDGE
    }

    #[test]
    fn keeps_window_events_on_the_taskbar_and_its_children() {
        let ev = |obj: i32, hwnd: isize| is_taskbar_event(obj, hwnd, TASKBAR_HWND, is_child);
        assert!(ev(OBJID_WINDOW.0, TASKBAR_HWND));
        assert!(ev(OBJID_WINDOW.0, BRIDGE));
        assert!(ev(OBJID_CLIENT.0, BRIDGE));
    }

    #[test]
    fn drops_other_explorer_windows_and_non_window_objects() {
        let ev = |obj: i32, hwnd: isize| is_taskbar_event(obj, hwnd, TASKBAR_HWND, is_child);
        // A File Explorer window being dragged.
        assert!(!ev(OBJID_WINDOW.0, FOLDER_WINDOW));
        // Cursor, caret and accessible child objects.
        assert!(!ev(-9, TASKBAR_HWND));
        assert!(!ev(-8, TASKBAR_HWND));
        assert!(!ev(5, BRIDGE));
        assert!(!ev(OBJID_WINDOW.0, 0));
        // No taskbar known yet.
        assert!(!is_taskbar_event(OBJID_WINDOW.0, BRIDGE, 0, is_child));
    }

    /// The strip state on a hidden window that stands in for the taskbar.
    /// The real taskbar is never looked up.
    struct Rig {
        state: State,
        events: std::sync::mpsc::Sender<StripEvent>,
        queries: Receiver<ButtonQuery>,
        results: Arc<std::sync::Mutex<Option<ButtonResult>>>,
        taskbar: HWND,
        ctl: HWND,
    }

    const EXPLORER: u32 = 0x7FFF_FFF0;
    const WIDGET: u32 = 0x7FFF_FFF4;

    fn hidden_window() -> HWND {
        // SAFETY: a system class and constant arguments.
        unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                1920,
                48,
                None,
                None,
                None,
                None,
            )
        }
        .expect("a hidden window")
    }

    impl Rig {
        /// One widget on the strip, next to the tray of [`bottom`].
        fn new() -> Self {
            register_classes().expect("window classes");
            let (taskbar, ctl) = (hidden_window(), hidden_window());
            let (events, rx) = std::sync::mpsc::channel();
            let (uia, queries, results) = UiaWorker::detached();
            let mut state = State::new(
                rx,
                None,
                ctl,
                Renderer::new().expect("renderer"),
                uia,
                Box::new(|| {}),
                Box::new(|_| {}),
                Box::new(|_, _| {}),
            );
            state.recreate(taskbar);
            let mut rig = Rig {
                state,
                events,
                queries,
                results,
                taskbar,
                ctl,
            };
            rig.send([StripEvent::Model(widget("12:34", 1))]);
            rig.see(bottom(), &[], Search::Always);
            rig
        }

        fn send<const N: usize>(&mut self, events: [StripEvent; N]) {
            for e in events {
                self.events.send(e).expect("the strip listens");
            }
            self.state.drain();
        }

        /// A tick that reads this from the taskbar.
        fn see(&mut self, info: TaskbarInfo, widgets: &[RECT], search: Search) {
            let widgets = widgets.iter().map(|&rect| Neighbour { pid: WIDGET, rect });
            self.state.observe(
                self.taskbar,
                EXPLORER,
                Some(info),
                widgets.collect(),
                search,
            );
        }

        /// Finishes the button search that is running.
        fn answer(&mut self, buttons: Option<Buttons>) {
            let query = self.queries.try_recv().expect("a running search");
            self.finish(query, buttons);
        }

        fn finish(&mut self, query: ButtonQuery, buttons: Option<Buttons>) {
            *self.results.lock().unwrap() = Some(ButtonResult { query, buttons });
            self.state.on_buttons();
        }

        /// Where the strip window is on the taskbar: (x, y, w, h).
        fn strip(&self) -> (i32, i32, i32, i32) {
            let (mut bar, mut r) = (RECT::default(), RECT::default());
            // SAFETY: our own windows and valid out pointers.
            unsafe {
                GetWindowRect(self.taskbar, &mut bar).unwrap();
                GetWindowRect(self.state.strip.expect("a strip"), &mut r).unwrap();
            }
            let at = (
                r.left - bar.left,
                r.top - bar.top,
                r.right - r.left,
                r.bottom - r.top,
            );
            assert_eq!(self.state.pos, Some(at));
            at
        }

        /// Where the strip starts and ends on a horizontal taskbar.
        fn span(&self) -> (i32, i32) {
            let (x, y, w, h) = self.strip();
            assert_eq!((y, h), (0, 48));
            assert!(w > 0);
            (x, x + w)
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.state.unhook();
            // SAFETY: our own windows; the strip goes with its parent.
            unsafe {
                let _ = DestroyWindow(self.taskbar);
                let _ = DestroyWindow(self.ctl);
            }
        }
    }

    fn widget(text: &str, generation: u64) -> StripModel {
        let slot = single("w1", "w1", SlotState::Ok(out(&[(text, None)])));
        StripModel {
            generation,
            ..model(vec![slot])
        }
    }

    /// One widget with a bar 100 wide that ran just now.
    fn moving(value: f64, per_second: f64, generation: u64) -> StripModel {
        let mut o = out(&[("", None)]);
        o.frames[0].blocks = vec![Block::Bar {
            value,
            color: Color::Default,
            width: Some(100),
            per_second,
        }];
        StripModel {
            generation,
            ran_at: HashMap::from([("w1".to_string(), Instant::now())]),
            ..model(vec![single("w1", "w1", SlotState::Ok(o))])
        }
    }

    #[test]
    fn a_moving_bar_arms_the_timer() {
        let mut rig = Rig::new();
        assert_eq!(rig.state.animate_in, None);
        rig.send([StripEvent::Model(moving(0.0, 0.01, 2))]);
        let wait = rig.state.animate_in.expect("a timer");
        assert!(wait > Duration::from_millis(500) && wait <= Duration::from_secs(1));
        // A model without one stops it.
        rig.send([StripEvent::Model(widget("12:34", 3))]);
        assert_eq!(rig.state.animate_in, None);
    }

    #[test]
    fn a_bar_at_its_end_does_not() {
        let mut rig = Rig::new();
        rig.send([StripEvent::Model(moving(1.0, 0.01, 2))]);
        assert_eq!(rig.state.animate_in, None);
    }

    #[test]
    fn a_hidden_strip_does_not() {
        let mut rig = Rig::new();
        rig.send([StripEvent::Model(moving(0.0, 0.01, 2))]);
        let shown = rig.state.key.clone();
        let hidden = TaskbarInfo {
            hidden: true,
            ..bottom()
        };
        rig.see(hidden, &[], Search::IfRowChanged);
        assert_eq!(rig.state.animate_in, None);
        // Later ticks do not redraw it either.
        std::thread::sleep(Duration::from_millis(1100));
        rig.see(hidden, &[], Search::IfRowChanged);
        assert_eq!(rig.state.key, shown);
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert!(rig.state.animate_in.is_some());
        assert_ne!(rig.state.key, shown);
    }

    #[test]
    fn a_run_with_the_same_output_puts_the_bar_back() {
        let mut rig = Rig::new();
        let mut model = moving(0.0, 0.5, 2);
        model.ran_at.insert(
            "w1".into(),
            Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
        );
        rig.send([StripEvent::Model(model)]);
        let at = |rig: &Rig| rig.state.key.as_ref().unwrap().moving[0].1[0];
        assert!(at(&rig) >= 50);
        rig.send([StripEvent::Model(moving(0.0, 0.5, 3))]);
        assert!(at(&rig) < 50);
    }

    /// Two frames of 2 s with `title` in 300 of room, and a maximum width.
    fn titled(title: &str, max: Option<u32>) -> StripModel {
        let mut o = out(&[(title, None), ("short", None)]);
        o.rotate = Some(2);
        if let Block::Text { width, scroll, .. } = &mut o.frames[0].blocks[0] {
            (*width, *scroll) = (Some(300), true);
        }
        let mut slot = single("w1", "w1", SlotState::Ok(o));
        if let SlotKind::Single { max_width, .. } = &mut slot.kind {
            *max_width = max;
        }
        StripModel {
            generation: 2,
            ..model(vec![slot])
        }
    }

    #[test]
    fn a_frame_stays_for_a_slide_in_the_room_its_slot_has() {
        let title = "A title of some length";
        for (info, max, slides) in [
            (bottom(), None, false),
            (bottom(), Some(48), true),
            (right_edge(), None, true),
        ] {
            let mut rig = Rig::new();
            rig.state.motion.enabled = true;
            rig.see(info, &[], Search::Always);
            rig.send([StripEvent::Model(titled(title, max))]);
            assert_eq!(rig.state.animate_in.is_some(), slides, "{max:?}");
            let state = &rig.state;
            let slide = |id: &str, f: &Frame| state.motion.slide_end(id, f, &state.renderer);
            let due = state.rot.next_due(&state.model, &slide).unwrap();
            let wait = due.saturating_duration_since(Instant::now());
            assert_eq!(wait > Duration::from_secs(3), slides, "{max:?}: {wait:?}");
        }
    }

    fn slid(rig: &Rig) -> i32 {
        rig.state.key.as_ref().unwrap().moving[0].1[0]
    }

    /// Shows `titled` in little room at the returned moment, and how long its
    /// title needs to slide past.
    fn sliding_title(rig: &mut Rig) -> (Instant, Duration) {
        rig.state.motion.enabled = true;
        rig.state.model = titled("A title of some length", Some(48));
        let t = Instant::now();
        rig.state.rotate_at(t);
        let s = &rig.state;
        let SlotKind::Single { state, .. } = &s.model.slots[0].kind else {
            unreachable!()
        };
        let frame = &layout::state_output(state).unwrap().frames[0];
        let total = s.motion.frame_slide("w1", frame, &s.renderer);
        assert!(total > Duration::from_secs(4), "{total:?}");
        (t, total)
    }

    #[test]
    fn a_title_does_not_jump_back_before_the_next_frame() {
        let mut rig = Rig::new();
        let (mut now, _) = sliding_title(&mut rig);
        let mut furthest = -1;
        while rig.state.rot.frame_index["w1"] == 0 {
            assert!(slid(&rig) >= furthest, "back from {furthest}");
            furthest = slid(&rig);
            now += rig.state.animate_in.expect("it still moves");
            rig.state.animate_at(now);
        }
        assert!(furthest > 30, "{furthest}");
    }

    #[test]
    fn a_title_that_changes_gets_its_whole_slide() {
        let mut rig = Rig::new();
        let (t, total) = sliding_title(&mut rig);
        let later = t + total - Duration::from_secs(1);
        rig.state.model = titled("Another title as long", Some(48));
        rig.state.model.generation = 3;
        rig.state.rotate_at(later);
        rig.state.rotate_at(t + total);
        assert_eq!(rig.state.rot.frame_index["w1"], 0);
        rig.state.rotate_at(later + total + Duration::from_secs(1));
        assert_eq!(rig.state.rot.frame_index["w1"], 1);
    }

    #[test]
    fn a_title_picked_by_hand_gets_its_whole_slide() {
        let mut rig = Rig::new();
        let (t, total) = sliding_title(&mut rig);
        rig.state.rotate_at(t + total);
        assert_eq!(rig.state.rot.frame_index["w1"], 1);
        let picked = t + total + Duration::from_secs(1);
        assert!(rig.state.rot.advance("w1", -1, &rig.state.model));
        rig.state.refresh_at(picked);
        rig.state
            .rotate_at(picked + total - Duration::from_millis(500));
        assert_eq!(rig.state.rot.frame_index["w1"], 0);
        rig.state.rotate_at(picked + total);
        assert_eq!(rig.state.rot.frame_index["w1"], 1);
    }

    #[test]
    fn the_last_step_is_not_missed_by_the_flyout() {
        let mut rig = Rig::new();
        rig.send([StripEvent::Model(moving(0.999, 0.01, 2))]);
        let before = slid(&rig);
        // The bar reaches its end between the strip's drawing and this.
        std::thread::sleep(Duration::from_millis(150));
        rig.state.set_flyout_hover(Some("w1".into()));
        assert!(rig.state.animate_in.is_some() || slid(&rig) > before);
    }

    #[test]
    fn without_animation_effects_nothing_slides() {
        let mut rig = Rig::new();
        rig.state.motion.enabled = false;
        rig.send([StripEvent::Model(titled(
            "A title of some length",
            Some(48),
        ))]);
        assert_eq!(rig.state.animate_in, None);
    }

    /// What the widget and the settings window were asked, in order:
    /// (instance, action) for a click on a button, (instance, "settings").
    type Asked = Arc<std::sync::Mutex<Vec<(String, String)>>>;

    fn icon_button(action: &str, label: &str, disabled: bool) -> Block {
        Block::Icon {
            name: Some("next".into()),
            src: None,
            tint: false,
            color: Color::Default,
            action: Some(action.into()),
            label: Some(label.into()),
            disabled,
        }
    }

    /// Two icon buttons and a text, with a tooltip of its own.
    fn buttons(a: Block, b: Block) -> SlotState {
        let mut o = out(&[("hello", Some("About the widget"))]);
        o.frames[0].blocks.splice(0..0, [a, b]);
        SlotState::Ok(o)
    }

    fn a_and_b() -> SlotState {
        buttons(
            icon_button("a", "Do a", false),
            icon_button("b", "Do b", false),
        )
    }

    fn as_model(slot: Slot, generation: u64) -> StripEvent {
        StripEvent::Model(StripModel {
            generation,
            ..model(vec![slot])
        })
    }

    /// Where `a`, `b` and the text are on a taskbar at the bottom.
    const A: (i32, i32) = (10, 20);
    const B: (i32, i32) = (40, 20);
    const TEXT: (i32, i32) = (70, 20);

    /// A strip with this slot that records what it asks for.
    fn asking(slot: Slot) -> (Rig, Asked) {
        let mut rig = Rig::new();
        let asked = Asked::default();
        let (actions, settings) = (asked.clone(), asked.clone());
        rig.state.on_action = Box::new(move |id, action| {
            actions.lock().unwrap().push((id.into(), action.into()));
        });
        rig.state.on_open_settings = Box::new(move |id| {
            let id = id.unwrap_or_default();
            settings.lock().unwrap().push((id, "settings".into()));
        });
        rig.send([as_model(slot, 2)]);
        (rig, asked)
    }

    fn with_buttons() -> (Rig, Asked) {
        asking(single("w1", "w1", a_and_b()))
    }

    fn click(rig: &mut Rig, from: (i32, i32), to: (i32, i32)) {
        rig.state.on_mouse_move(from);
        rig.state.on_left_down(from);
        rig.state.on_mouse_move(to);
        rig.state.on_left_up(to);
    }

    fn list(asked: &Asked) -> Vec<String> {
        let asked = asked.lock().unwrap();
        asked
            .iter()
            .map(|(id, what)| format!("{id} {what}"))
            .collect()
    }

    fn mark(rig: &Rig) -> Option<ButtonMark> {
        rig.state.key.as_ref().unwrap().button
    }

    #[test]
    fn a_click_on_a_button_sends_its_action() {
        let (mut rig, asked) = with_buttons();
        click(&mut rig, A, A);
        assert_eq!(list(&asked), ["w1 a"]);
    }

    #[test]
    fn two_quick_clicks_are_two_actions() {
        let (mut rig, asked) = with_buttons();
        click(&mut rig, B, B);
        click(&mut rig, B, B);
        assert_eq!(list(&asked), ["w1 b", "w1 b"]);
    }

    #[test]
    fn a_click_beside_a_button_opens_the_settings() {
        let (mut rig, asked) = with_buttons();
        click(&mut rig, TEXT, TEXT);
        assert_eq!(list(&asked), ["w1 settings"]);
    }

    #[test]
    fn a_disabled_button_does_nothing() {
        let state = buttons(
            icon_button("a", "Do a", true),
            icon_button("b", "Do b", false),
        );
        let (mut rig, asked) = asking(single("w1", "w1", state));
        click(&mut rig, A, A);
        assert!(list(&asked).is_empty());
        assert_eq!(mark(&rig), None);
    }

    #[test]
    fn press_and_release_must_be_on_the_same_button() {
        let (mut rig, asked) = with_buttons();
        for (from, to) in [(A, B), (A, TEXT), (TEXT, A)] {
            click(&mut rig, from, to);
            assert!(list(&asked).is_empty(), "{from:?} to {to:?}");
        }
        // A release without a press.
        rig.state.on_left_up(A);
        assert!(list(&asked).is_empty());
    }

    #[test]
    fn a_button_that_changed_under_the_press_does_nothing() {
        let (mut rig, asked) = with_buttons();
        rig.state.on_mouse_move(A);
        rig.state.on_left_down(A);
        let other = buttons(
            icon_button("c", "Do c", false),
            icon_button("b", "Do b", false),
        );
        rig.send([as_model(single("w1", "w1", other), 3)]);
        rig.state.on_left_up(A);
        assert!(list(&asked).is_empty());
    }

    #[test]
    fn leaving_the_strip_forgets_the_press() {
        let (mut rig, asked) = with_buttons();
        for at in [A, TEXT] {
            rig.state.on_mouse_move(at);
            rig.state.on_left_down(at);
            rig.state.on_mouse_leave();
            assert_eq!(mark(&rig), None);
            rig.state.on_mouse_move(at);
            rig.state.on_left_up(at);
        }
        assert!(list(&asked).is_empty());
    }

    #[test]
    fn a_button_in_a_group_acts_and_the_rest_steps_on() {
        let members = vec![("m1", a_and_b()), ("m2", a_and_b())];
        let (mut rig, asked) = asking(group("g", members));
        click(&mut rig, B, B);
        assert_eq!(list(&asked), ["m1 b"]);
        assert_eq!(rig.state.rot.group_index["g"], 0);
        click(&mut rig, TEXT, TEXT);
        assert_eq!(rig.state.rot.group_index["g"], 1);
        click(&mut rig, B, B);
        assert_eq!(list(&asked), ["m1 b", "m2 b"]);
    }

    #[test]
    fn the_tooltip_is_the_label_of_the_button() {
        let state = |label: &str| {
            buttons(
                icon_button("a", label, false),
                icon_button("b", "Do b", true),
            )
        };
        let (mut rig, _) = asking(single("w1", "w1", state("Pause")));
        let tip = |rig: &Rig| rig.state.tooltip_target().unwrap();
        rig.state.on_mouse_move(TEXT);
        let (text, slot, _) = tip(&rig);
        assert_eq!(text, "About the widget");
        rig.state.on_mouse_move(B);
        let (text, area, beside) = tip(&rig);
        assert_eq!((text.as_str(), beside), ("Do b", false));
        // Next to the button, not to the whole widget.
        assert_eq!((area.left, area.right), (slot.left + 32, slot.left + 56));
        assert_eq!((area.top, area.bottom), (slot.top, slot.bottom));
        rig.state.on_mouse_move(A);
        assert_eq!(tip(&rig).0, "Pause");
        rig.send([as_model(single("w1", "w1", state("Play")), 3)]);
        assert_eq!(tip(&rig).0, "Play");
    }

    #[test]
    fn a_button_that_appears_under_the_pointer_gets_its_tooltip() {
        let (mut rig, _) = with_buttons();
        // Whether the delay before a tooltip was running; stops it.
        let waiting = |rig: &Rig| {
            // SAFETY: a timer on our own window.
            unsafe { KillTimer(Some(rig.ctl), T_TOOLTIP) }.is_ok()
        };
        rig.state.on_mouse_move(A);
        assert!(waiting(&rig));
        // This widget has no tooltip, so nothing shows after the delay.
        rig.send([StripEvent::Model(widget("a text as wide as before", 3))]);
        waiting(&rig);
        rig.send([as_model(single("w1", "w1", a_and_b()), 4)]);
        assert!(waiting(&rig));
        // The same button in a next run does not start it again.
        rig.send([as_model(single("w1", "w1", a_and_b()), 5)]);
        assert!(!waiting(&rig));
    }

    #[test]
    fn the_highlight_follows_a_new_model() {
        let (mut rig, _) = with_buttons();
        let on = |index, pressed| Some(ButtonMark { index, pressed });
        rig.state.on_mouse_move(TEXT);
        assert_eq!(mark(&rig), None);
        rig.state.on_mouse_move(A);
        assert_eq!(mark(&rig), on(0, false));
        rig.state.on_mouse_move(B);
        assert_eq!(mark(&rig), on(1, false));
        rig.state.on_left_down(B);
        assert_eq!(mark(&rig), on(1, true));
        // The press is still for `b` while the pointer is elsewhere.
        rig.state.on_mouse_move(A);
        assert_eq!(mark(&rig), on(0, false));
        rig.state.on_left_up(A);
        rig.send([StripEvent::Model(widget("a text as wide as before", 3))]);
        assert_eq!(mark(&rig), None);
        rig.send([as_model(single("w1", "w1", a_and_b()), 4)]);
        assert!(mark(&rig).is_some());
    }

    #[test]
    fn the_highlight_stays_when_the_strip_grows() {
        let (mut rig, _) = with_buttons();
        let left = rig.span().0;
        rig.state.on_mouse_move(B);
        let mut wider = a_and_b();
        if let SlotState::Ok(o) = &mut wider {
            // The strip ends at the same place, so it starts further left.
            o.frames[0].blocks.insert(0, text("wide"));
        }
        rig.send([as_model(single("w1", "w1", wider), 3)]);
        assert!(rig.span().0 < left);
        let (index, pressed) = (2, false);
        assert_eq!(mark(&rig), Some(ButtonMark { index, pressed }));
    }

    #[test]
    fn a_strip_that_goes_from_under_the_pointer_forgets_it() {
        let (mut rig, asked) = with_buttons();
        rig.state.on_mouse_move(B);
        rig.state.on_left_down(B);
        rig.state.tracking_mouse = true;
        rig.send([StripEvent::Model(model(vec![]))]);
        assert_eq!(rig.state.pos, None);
        assert_eq!(rig.state.hover, None);
        assert_eq!(rig.state.rot.paused_slot, None);
        assert!(
            !rig.state.tracking_mouse,
            "or it is not told when it leaves"
        );
        // Back, and the button comes up: that was no click on it.
        rig.send([as_model(single("w1", "w1", a_and_b()), 3)]);
        rig.state.on_left_up(B);
        assert!(list(&asked).is_empty());
    }

    #[test]
    fn a_button_works_on_the_side_of_the_screen() {
        let (mut rig, asked) = with_buttons();
        rig.see(right_edge(), &[], Search::Always);
        click(&mut rig, (5, 40), (60, 40));
        assert_eq!(list(&asked), ["w1 b"]);
        let (text, area, beside) = rig.state.tooltip_target().unwrap();
        assert_eq!((text.as_str(), beside), ("Do b", true));
        assert_eq!((area.right - area.left, area.bottom - area.top), (72, 24));
    }

    #[test]
    fn a_button_in_the_flyout_sends_its_action_and_keeps_it_open() {
        let (mut rig, asked) = with_buttons();
        let s = &mut rig.state;
        let key = FlyoutKey {
            generation: 2,
            dots: true,
            groups: Vec::new(),
            frames: Vec::new(),
            moving: Vec::new(),
            rows: vec!["w1".into()],
            hover: None,
            button: None,
            scroll: 0,
            palette: s.palette,
            dpi: 96,
            anchor: rect(0, 0, 0, 0),
            work: rect(0, 0, 0, 0),
            edge: layout::Edge::Bottom,
        };
        let geometry = layout::FlyoutGeometry {
            rect: rect(100, 200, 260, 256),
            rows: vec![rect(8, 8, 152, 48)],
        };
        s.flyout.open = true;
        s.flyout.drawn(key, geometry);
        // The same places as on the strip, in the row.
        let row = |(x, y): (i32, i32)| (x + 8, y + 8);
        s.flyout.left = Some(s.flyout_press(row(B)));
        s.flyout_release(row(B));
        assert_eq!(list(&asked), ["w1 b"]);
        assert!(s.flyout.open);
        s.flyout.left = Some(s.flyout_press(row(A)));
        s.flyout_release(row(TEXT));
        assert_eq!(list(&asked).len(), 1);
        assert!(s.flyout.open);
        s.flyout.hover = Some("w1".into());
        s.flyout.pointer_at = Some(row(A));
        let (text, area, _) = s.tooltip_target().unwrap();
        assert_eq!(text, "Do a");
        assert_eq!(area, rect(112, 208, 136, 248));
        s.flyout.left = Some(s.flyout_press(row(TEXT)));
        s.flyout_release(row(TEXT));
        assert_eq!(list(&asked), ["w1 b", "w1 settings"]);
        assert!(!s.flyout.open);
    }

    /// `w1` fills the strip, so `w2` with a title that slides is behind "+N".
    fn with_a_hidden_title(rig: &mut Rig, title: &str, generation: u64) {
        let fixed = |s: &str, w, slides| {
            let mut b = text(s);
            if let Block::Text { width, scroll, .. } = &mut b {
                (*width, *scroll) = (Some(w), slides);
            }
            b
        };
        let shows = |id: &str, blocks| {
            let mut o = out(&[("", None)]);
            o.frames[0].blocks = blocks;
            single(id, id, SlotState::Ok(o))
        };
        let wide = vec![fixed("a", 250, false), fixed("b", 250, false)];
        rig.state.motion.enabled = true;
        rig.state.model = StripModel {
            generation,
            ..model(vec![
                shows("w1", wide),
                shows("w2", vec![fixed(title, 60, true)]),
            ])
        };
        rig.state.full_length = None;
    }

    /// Opens the flyout at `now`, without showing its window.
    fn open_unseen(rig: &mut Rig, now: Instant) {
        let s = &mut rig.state;
        assert_eq!(s.layout.overflow, ["w2"]);
        s.flyout.window(s.ctl).expect("a flyout");
        s.flyout.open = true;
        s.refresh_at(now);
        assert!(s.flyout.open);
    }

    /// How far the title in the flyout has slid `secs` after `t`; -1 at rest.
    fn slid_in_flyout(rig: &mut Rig, t: Instant, secs: u64) -> i32 {
        rig.state.refresh_at(t + Duration::from_secs(secs));
        rig.state.flyout.key.as_ref().unwrap().moving[0].1[0]
    }

    /// A second of sliding, give or take the rounding of a pixel.
    const HALFWAY: std::ops::RangeInclusive<i32> = 29..=30;

    const TITLE: &str = "A title that is quite a bit longer than its room";

    #[test]
    fn a_title_behind_plus_n_slides_when_the_flyout_opens() {
        let mut rig = Rig::new();
        with_a_hidden_title(&mut rig, TITLE, 2);
        let t = Instant::now();
        rig.state.rotate_at(t);
        // Its slide is long over by now.
        let t = t + Duration::from_secs(60);
        open_unseen(&mut rig, t);
        assert_eq!(slid_in_flyout(&mut rig, t, 1), -1);
        assert!(HALFWAY.contains(&slid_in_flyout(&mut rig, t, 3)));
        assert!(rig.state.animate_in.is_some());
        // Once: then it rests.
        assert_eq!(slid_in_flyout(&mut rig, t, 50), -1);
        assert_eq!(rig.state.animate_in, None);
        // And again each time the flyout opens.
        rig.state.close_flyout(false);
        let t = t + Duration::from_secs(60);
        open_unseen(&mut rig, t);
        assert!(HALFWAY.contains(&slid_in_flyout(&mut rig, t, 3)));
    }

    #[test]
    fn an_update_in_an_open_flyout_restarts_only_other_text() {
        let mut rig = Rig::new();
        with_a_hidden_title(&mut rig, TITLE, 2);
        let t = Instant::now();
        rig.state.rotate_at(t);
        let t = t + Duration::from_secs(60);
        open_unseen(&mut rig, t);
        with_a_hidden_title(&mut rig, TITLE, 3);
        rig.state.rotate_at(t + Duration::from_secs(2));
        assert!(HALFWAY.contains(&slid_in_flyout(&mut rig, t, 3)));
        with_a_hidden_title(&mut rig, "Another title that is a lot longer than it", 4);
        let t = t + Duration::from_secs(3);
        rig.state.rotate_at(t);
        assert_eq!(slid_in_flyout(&mut rig, t, 1), -1);
        assert!(HALFWAY.contains(&slid_in_flyout(&mut rig, t, 3)));
    }

    #[test]
    fn nothing_is_drawn_while_the_pc_is_locked() {
        let mut rig = Rig::new();
        rig.send([StripEvent::Model(moving(0.0, 0.01, 2))]);
        let shown = rig.state.key.clone();
        rig.state.set_locked(true);
        assert_eq!(rig.state.animate_in, None);
        // Neither for time that passes, nor for a new model or a tick.
        let later = Instant::now() + Duration::from_secs(20);
        rig.state.rotate_at(later);
        rig.send([StripEvent::Model(moving(0.5, 0.01, 3))]);
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert_eq!(rig.state.key, shown);
        assert_eq!(rig.state.animate_in, None);
    }

    #[test]
    fn unlocking_shows_what_is_right_now() {
        let mut rig = Rig::new();
        rig.send([StripEvent::Model(moving(0.0, 0.01, 2))]);
        rig.state.set_locked(true);
        rig.send([StripEvent::Model(moving(0.5, 0.01, 3))]);
        rig.state.set_locked(false);
        let key = rig.state.key.as_ref().unwrap();
        assert_eq!(key.generation, 3);
        assert_eq!(slid(&rig), 50);
        assert!(rig.state.animate_in.is_some());
    }

    /// What the scheduler was told: the instances that someone can see.
    fn seen(rig: &Rig) -> Vec<String> {
        match rig.state.on_screen.as_ref().expect("the strip tells") {
            OnScreen::Nothing => vec!["nothing".into()],
            OnScreen::Instances(ids) => {
                let mut ids: Vec<String> = ids.iter().cloned().collect();
                ids.sort();
                ids
            }
        }
    }

    #[test]
    fn tells_which_widgets_someone_can_see() {
        let mut rig = Rig::new();
        assert_eq!(seen(&rig), ["w1"]);
        // Also while it loads. Of a group only the member that is shown.
        let loading = StripModel {
            generation: 2,
            ..model(vec![
                single("w1", "w1", SlotState::Loading),
                group(
                    "g",
                    vec![("a", SlotState::Loading), ("b", SlotState::Loading)],
                ),
            ])
        };
        rig.send([StripEvent::Model(loading)]);
        assert_eq!(seen(&rig), ["a", "w1"]);
        rig.state.rotate_at(Instant::now() + Duration::from_secs(6));
        assert_eq!(seen(&rig), ["b", "w1"]);
        // All of them hide.
        rig.send([StripEvent::Model(StripModel {
            generation: 3,
            ..model(vec![])
        })]);
        assert_eq!(seen(&rig), [] as [&str; 0]);
    }

    #[test]
    fn a_widget_behind_plus_n_is_seen_only_in_the_open_flyout() {
        let mut rig = Rig::new();
        with_a_hidden_title(&mut rig, "title", 2);
        rig.state.refresh();
        assert_eq!(seen(&rig), ["w1"]);
        open_unseen(&mut rig, Instant::now());
        assert_eq!(seen(&rig), ["w1", "w2"]);
        rig.state.close_flyout(false);
        assert_eq!(seen(&rig), ["w1"]);
    }

    #[test]
    fn nothing_is_seen_on_a_taskbar_without_any_room() {
        let mut rig = Rig::new();
        let full = TaskbarInfo {
            start_left: Some(4),
            buttons_right: 1698,
            ..bottom()
        };
        rig.see(full, &[], Search::IfRowChanged);
        assert!(rig.state.layout.items.is_empty() && rig.state.layout.overflow.is_empty());
        assert_eq!(seen(&rig), [] as [&str; 0]);
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert_eq!(seen(&rig), ["w1"]);
    }

    #[test]
    fn nothing_is_seen_while_locked_off_hidden_or_covered() {
        let mut rig = Rig::new();
        rig.state.set_locked(true);
        assert_eq!(seen(&rig), ["nothing"]);
        // Nor does a new model change that.
        rig.send([StripEvent::Model(widget("12:35", 2))]);
        assert_eq!(seen(&rig), ["nothing"]);
        rig.state.set_screen_off(true);
        rig.state.set_locked(false);
        assert_eq!(seen(&rig), ["nothing"]);
        rig.state.set_screen_off(false);
        assert_eq!(seen(&rig), ["w1"]);
        let hidden = TaskbarInfo {
            hidden: true,
            ..bottom()
        };
        rig.see(hidden, &[], Search::IfRowChanged);
        assert_eq!(seen(&rig), ["nothing"]);
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert_eq!(seen(&rig), ["w1"]);
        // A full-screen app. The strip itself stays as it is.
        let strip = rig.strip();
        let covered = TaskbarInfo {
            covered: true,
            ..bottom()
        };
        rig.see(covered, &[], Search::IfRowChanged);
        assert_eq!(seen(&rig), ["nothing"]);
        assert_eq!(rig.strip(), strip);
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert_eq!(seen(&rig), ["w1"]);
        // Explorer is gone.
        rig.state.observe(
            rig.taskbar,
            EXPLORER,
            None,
            Vec::new(),
            Search::IfRowChanged,
        );
        assert_eq!(seen(&rig), ["nothing"]);
    }

    #[test]
    fn a_dimmed_screen_is_not_off() {
        assert_eq!([0, 1, 2].map(is_screen_off), [true, false, false]);
    }

    #[test]
    fn reads_the_screen_from_the_message_of_windows() {
        #[repr(C)]
        struct Message {
            setting: windows::core::GUID,
            length: u32,
            value: u32,
        }
        let read = |event: u32, setting, length, value| {
            let m = Message {
                setting,
                length,
                value,
            };
            let at = LPARAM(&m as *const Message as isize);
            // SAFETY: laid out as the setting of Windows, and alive.
            unsafe { screen_change(WPARAM(event as usize), at) }
        };
        let (event, screen) = (PBT_POWERSETTINGCHANGE, GUID_SESSION_DISPLAY_STATUS);
        assert_eq!(read(event, screen, 4, 0), Some(true));
        assert_eq!(read(event, screen, 4, 1), Some(false));
        assert_eq!(read(event, screen, 0, 0), None);
        assert_eq!(read(event, windows::core::GUID::zeroed(), 4, 0), None);
        // The PC wakes up.
        assert_eq!(read(18, screen, 4, 0), None);
        // SAFETY: a null setting is not read.
        let nothing = unsafe { screen_change(WPARAM(event as usize), LPARAM(0)) };
        assert_eq!(nothing, None);
    }

    #[test]
    fn only_locking_and_unlocking_count() {
        assert_eq!(lock_change(7), Some(true));
        assert_eq!(lock_change(8), Some(false));
        // Someone signs in, or a remote desktop connects.
        assert_eq!(lock_change(5), None);
        assert_eq!(lock_change(3), None);
    }

    /// A taskbar at the bottom: Start at 800, apps up to 1100, tray at 1700.
    fn bottom() -> TaskbarInfo {
        TaskbarInfo {
            vertical: false,
            taskbar: rect(0, 1032, 1920, 1080),
            tray_left: 1700,
            buttons_right: 1100,
            start_left: Some(800),
            dpi: 96,
            hidden: false,
            covered: false,
        }
    }

    /// The same taskbar on the right edge, along it: Start at 400, apps up
    /// to 600, tray at 900.
    fn right_edge() -> TaskbarInfo {
        TaskbarInfo {
            vertical: true,
            taskbar: rect(0, 1848, 1080, 1920),
            tray_left: 900,
            buttons_right: 600,
            start_left: Some(400),
            dpi: 96,
            hidden: false,
            covered: false,
        }
    }

    /// Another widget in the row of [`bottom`].
    fn row(left: i32, right: i32) -> RECT {
        rect(left, 1032, right, 1080)
    }

    /// The buttons of [`bottom`], with the weather button at its left edge.
    fn with_weather() -> Buttons {
        Buttons {
            vertical: false,
            right: 1100,
            start_left: Some(800),
            before_start: vec![row(0, 150)],
        }
    }

    fn place(side: Side, offset: u32) -> StripEvent {
        StripEvent::Place(Place { side, offset })
    }

    /// A widget with two frames, and a group of two widgets.
    fn rotating(generation: u64) -> StripModel {
        let two = |tip| SlotState::Ok(out(&[("12:34", Some(tip)), ("56:78", Some("second"))]));
        let once = |text| SlotState::Ok(out(&[(text, None)]));
        StripModel {
            generation,
            ..model(vec![
                single("w1", "w1", two("first")),
                group("g", vec![("a", once("ab")), ("b", once("cd"))]),
            ])
        }
    }

    #[test]
    fn dots_go_and_come_back_at_once() {
        for info in [bottom(), right_edge()] {
            let mut rig = Rig::new();
            rig.see(info, &[], Search::Always);
            rig.send([StripEvent::Model(rotating(2))]);
            let dots = |rig: &Rig| -> Vec<bool> {
                let items = &rig.state.layout.items;
                items.iter().map(|p| p.dots).collect()
            };
            let (length, key) = (rig.state.length_px, rig.state.key.clone());
            assert_eq!(dots(&rig), [true, true]);
            rig.send([StripEvent::Dots(false)]);
            assert_eq!(dots(&rig), [false, false]);
            assert_ne!(rig.state.key, key);
            // 6 for each of the two, only on the side of the screen.
            let less = if info.vertical { 12 } else { 0 };
            assert_eq!(length - rig.state.length_px, less);
            rig.strip();
            rig.send([StripEvent::Dots(true)]);
            assert_eq!(dots(&rig), [true, true]);
            assert_eq!(rig.state.length_px, length);
        }
    }

    #[test]
    fn a_button_is_where_it_is_drawn_without_dots() {
        let mut two = a_and_b();
        if let SlotState::Ok(o) = &mut two {
            o.frames.push(out(&[("short", None)]).frames.remove(0));
        }
        let (mut rig, asked) = asking(single("w1", "w1", two));
        rig.see(right_edge(), &[], Search::Always);
        rig.send([StripEvent::Dots(false)]);
        // `a` takes 3 to 29 and `b` 29 to 55: just inside each end.
        for y in [4, 28, 30, 54] {
            click(&mut rig, (30, y), (30, y));
        }
        assert_eq!(list(&asked), ["w1 a", "w1 a", "w1 b", "w1 b"]);
    }

    #[test]
    fn rotating_scrolling_and_clicking_work_without_dots() {
        for info in [bottom(), right_edge()] {
            let steps = [true, false].map(|dots| {
                let mut rig = Rig::new();
                rig.see(info, &[], Search::Always);
                rig.send([StripEvent::Dots(dots), StripEvent::Model(rotating(2))]);
                let shown = |rig: &Rig| -> Vec<(String, usize)> {
                    let items = &rig.state.layout.items;
                    let frames = items.iter().map(|p| p.frame.clone().unwrap());
                    frames.map(|f| (f.instance_id, f.frame_index)).collect()
                };
                let middle = |rig: &Rig, i: usize| {
                    let p = &rig.state.layout.items[i];
                    let along = (p.x_dip + p.width_dip / 2.0) as i32;
                    if info.vertical {
                        (30, along)
                    } else {
                        (along, 20)
                    }
                };
                let mut seen = vec![shown(&rig)];
                // By itself.
                rig.state.rotate_at(Instant::now() + Duration::from_secs(7));
                seen.push(shown(&rig));
                for i in [0, 1] {
                    let at = middle(&rig, i);
                    rig.state.on_wheel(at, -(WHEEL_DELTA as i16));
                    seen.push(shown(&rig));
                }
                let at = middle(&rig, 1);
                click(&mut rig, at, at);
                seen.push(shown(&rig));
                seen
            });
            assert_eq!(steps[0], steps[1]);
            assert!(steps[1].windows(2).all(|w| w[0] != w[1]), "{:?}", steps[1]);
        }
    }

    /// Where the tooltip is open, along the taskbar, and where the only
    /// widget is.
    fn tooltip_and_widget(rig: &Rig) -> (Option<(i32, i32)>, (i32, i32)) {
        let shown = rig.state.tooltip_shown.as_ref();
        (shown.map(|(_, r)| (r.left, r.right)), rig.span())
    }

    /// A strip at `side` with the tooltip of its widget open.
    fn with_open_tooltip(side: Side) -> Rig {
        let mut rig = Rig::new();
        let tip = SlotState::Ok(out(&[("12:34", Some("About the widget"))]));
        rig.send([as_model(single("w1", "w1", tip), 2), place(side, 0)]);
        rig.state.on_mouse_move((10, 20));
        rig.state.show_tooltip();
        let (tooltip, widget) = tooltip_and_widget(&rig);
        assert_eq!(tooltip, Some(widget));
        rig
    }

    #[test]
    fn an_open_tooltip_follows_the_extra_space() {
        for side in [Side::Tray, Side::Left] {
            let mut rig = with_open_tooltip(side);
            let before = rig.span();
            rig.send([place(side, 100)]);
            let (tooltip, widget) = tooltip_and_widget(&rig);
            assert_ne!(widget, before);
            assert_eq!(tooltip, Some(widget));
        }
    }

    #[test]
    fn an_open_tooltip_closes_when_the_strip_goes_to_the_other_end() {
        for (from, to) in [(Side::Tray, Side::Left), (Side::Left, Side::Tray)] {
            let mut rig = with_open_tooltip(from);
            rig.send([place(to, 0)]);
            assert_eq!(tooltip_and_widget(&rig).0, None);
        }
    }

    #[test]
    fn an_open_tooltip_follows_when_others_move_the_strip() {
        let mut rig = with_open_tooltip(Side::Tray);
        rig.see(bottom(), &[row(1500, 1690)], Search::IfRowChanged);
        assert_eq!(rig.span().1, 1498);
        let (tooltip, widget) = tooltip_and_widget(&rig);
        assert_eq!(tooltip, Some(widget));
        // The weather button, which a search finds.
        let mut rig = with_open_tooltip(Side::Left);
        rig.answer(Some(with_weather()));
        assert_eq!(rig.span().0, 152);
        let (tooltip, widget) = tooltip_and_widget(&rig);
        assert_eq!(tooltip, Some(widget));
    }

    #[test]
    fn strip_follows_another_widget() {
        let mut rig = Rig::new();
        assert_eq!(rig.span().1, 1698);
        // It appears, moves and goes away.
        rig.see(bottom(), &[row(1500, 1690)], Search::IfRowChanged);
        assert_eq!(rig.span().1, 1498);
        rig.see(bottom(), &[row(1400, 1690)], Search::IfRowChanged);
        assert_eq!(rig.span().1, 1398);
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert_eq!(rig.span().1, 1698);
    }

    #[test]
    fn strip_listens_to_the_process_of_another_widget() {
        let mut rig = Rig::new();
        assert_eq!(rig.state.hooked_pids, [EXPLORER]);
        rig.see(bottom(), &[row(1500, 1690)], Search::IfRowChanged);
        assert_eq!(rig.state.hooked_pids, [EXPLORER, WIDGET]);
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert_eq!(rig.state.hooked_pids, [EXPLORER]);
    }

    #[test]
    fn a_new_position_applies_at_once() {
        let mut rig = Rig::new();
        rig.send([place(Side::Left, 0)]);
        assert_eq!(rig.span().0, 2);
        rig.send([place(Side::Left, 100)]);
        assert_eq!(rig.span().0, 102);
        rig.send([place(Side::Tray, 50)]);
        assert_eq!(rig.span().1, 1648);
    }

    #[test]
    fn the_last_of_several_positions_wins() {
        let mut rig = Rig::new();
        rig.send([place(Side::Left, 100), place(Side::Tray, 50)]);
        assert_eq!(rig.span().1, 1648);
    }

    #[test]
    fn a_position_and_a_model_sent_together_both_apply() {
        let mut rig = Rig::new();
        let (start, end) = rig.span();
        rig.send([
            place(Side::Left, 0),
            StripEvent::Model(widget("a much longer text than before", 2)),
        ]);
        let (x, right) = rig.span();
        assert_eq!(x, 2);
        assert!(right - x > end - start);
    }

    #[test]
    fn the_menu_has_the_last_update_that_was_sent() {
        let update = |v: Option<&str>| StripEvent::Update(v.map(String::from));
        let mut rig = Rig::new();
        let first = |rig: &mut Rig| {
            let spec = rig.state.context_menu((-1, -1));
            labels(&spec)[0].to_string()
        };
        assert_eq!(first(&mut rig), "Open Perchbar settings");
        rig.send([update(Some("0.5.0")), update(Some("0.6.0"))]);
        assert_eq!(first(&mut rig), "Update to 0.6.0...");
        // Other news leaves it alone.
        rig.send([place(Side::Left, 0)]);
        assert_eq!(first(&mut rig), "Update to 0.6.0...");
        rig.send([update(None)]);
        assert_eq!(first(&mut rig), "Open Perchbar settings");
    }

    #[test]
    fn the_update_command_opens_the_settings_at_the_update() {
        let mut rig = Rig::new();
        let (opened, focus) = std::sync::mpsc::channel();
        rig.state.on_open_settings = Box::new(move |id| opened.send(id).unwrap());
        let spec = context_menu_spec(None, Some("0.5.0"));
        rig.state.on_menu(ID_UPDATE, &spec);
        assert_eq!(focus.try_recv().unwrap().as_deref(), Some("@update"));
    }

    #[test]
    fn another_start_names_what_the_settings_show() {
        for view in [None, Some(View::Update), Some(View::WhatsNew)] {
            assert_eq!(settings_view(settings_command(view)), Some(view));
        }
        for id in [0, ID_REFRESH, ID_HIDE, ID_QUIT, ID_WIDGET_SETTINGS, 99] {
            assert_eq!(settings_view(id), None, "{id}");
        }
    }

    #[test]
    fn found_buttons_move_the_strip() {
        let mut rig = Rig::new();
        rig.send([place(Side::Left, 0)]);
        rig.answer(Some(with_weather()));
        assert_eq!(rig.span().0, 152);
    }

    #[test]
    fn a_found_start_button_makes_room_on_the_left() {
        let mut rig = Rig::new();
        rig.send([place(Side::Left, 0)]);
        let unknown = TaskbarInfo {
            start_left: None,
            ..bottom()
        };
        rig.see(unknown, &[], Search::IfRowChanged);
        assert_eq!(rig.span().1, 1698);
        rig.answer(Some(Buttons {
            before_start: Vec::new(),
            ..with_weather()
        }));
        assert_eq!(rig.span().0, 2);
    }

    #[test]
    fn a_failed_search_keeps_the_last_buttons() {
        let mut rig = Rig::new();
        rig.send([place(Side::Left, 0)]);
        rig.answer(Some(with_weather()));
        rig.see(bottom(), &[], Search::Always);
        rig.answer(None);
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert_eq!(rig.span().0, 152);
    }

    #[test]
    fn buttons_of_another_taskbar_are_ignored() {
        let mut rig = Rig::new();
        rig.send([place(Side::Left, 0)]);
        let mut query = rig.queries.try_recv().expect("a running search");
        query.taskbar += 1;
        rig.finish(query, Some(with_weather()));
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert_eq!(rig.span().0, 2);
    }

    #[test]
    fn strip_turns_with_the_taskbar() {
        let mut rig = Rig::new();
        rig.see(right_edge(), &[], Search::IfRowChanged);
        let (x, y, w, h) = rig.strip();
        assert_eq!((x, w, y + h), (0, 72, 898));
        assert!(h > 0);
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert_eq!(rig.span().1, 1698);
    }

    #[test]
    fn a_turned_taskbar_is_searched_again() {
        let mut rig = Rig::new();
        rig.answer(Some(with_weather()));
        rig.see(bottom(), &[], Search::IfRowChanged);
        assert!(rig.queries.try_recv().is_err(), "nothing changed");
        rig.see(right_edge(), &[], Search::IfRowChanged);
        let query = rig.queries.try_recv().expect("a new search");
        assert!(query.vertical);
        assert_eq!(query.taskbar, rig.taskbar.0 as isize);
        assert_eq!(query.taskbar_rect, right_edge().taskbar);
        assert_eq!(query.tray_left, 900);
    }

    #[test]
    fn buttons_from_before_the_turn_are_ignored() {
        let mut rig = Rig::new();
        rig.send([place(Side::Left, 0)]);
        rig.answer(Some(with_weather()));
        rig.see(right_edge(), &[], Search::IfRowChanged);
        assert_eq!(rig.strip().1, 2);
        // A search that started before the turn ends after it.
        rig.answer(Some(with_weather()));
        assert_eq!(rig.strip().1, 2);
        assert_eq!(rig.state.info, Some(right_edge()));
    }

    #[test]
    fn a_taskbar_on_another_edge_drops_the_hover() {
        let top = TaskbarInfo {
            taskbar: rect(0, 0, 1920, 48),
            ..bottom()
        };
        for moved in [right_edge(), top] {
            let mut rig = Rig::new();
            rig.state.set_hover(Some("w1".into()));
            rig.see(bottom(), &[], Search::IfRowChanged);
            assert_eq!(rig.state.rot.paused_slot.as_deref(), Some("w1"));
            rig.see(moved, &[], Search::IfRowChanged);
            assert_eq!(rig.state.hover, None);
            assert_eq!(rig.state.rot.paused_slot, None);
        }
    }
}
