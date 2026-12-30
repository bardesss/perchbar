//! Finds the app buttons' right edge with UI Automation, on a worker thread.
//!
//! UI Automation calls are cross-process and can take hundreds of ms, or
//! until a timeout when Explorer is busy. The strip thread owns a child of
//! Explorer's taskbar, so it must never block on Explorer: a blocked strip
//! thread stalls taskbar input and any synchronous message Explorer sends
//! it. So one MTA worker that owns no windows does all UI Automation work.
//! The strip sends requests through [`UiaWorker::request`] (coalesced: at
//! most one in flight and one pending) and gets results through a shared
//! slot plus a notify callback that posts a message to the strip thread.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationCondition, TreeScope_Descendants, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_ControlTypePropertyId,
};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

use crate::strip::placement::{self, Buttons};

/// UI Automation timeouts, so a hung Explorer cannot stall the worker for long.
const UIA_CONNECTION_TIMEOUT_MS: u32 = 2000;
const UIA_TRANSACTION_TIMEOUT_MS: u32 = 2000;
/// Automation id of the Start button.
const START_ID: &str = "StartButton";
/// A search slower than this is logged.
const UIA_SLOW_MS: u128 = 50;

/// What to search: the taskbar, plus its rect and tray edge for filtering
/// (see [`placement::along`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ButtonQuery {
    /// Taskbar HWND as an integer, so the query can cross threads.
    pub taskbar: isize,
    pub vertical: bool,
    pub taskbar_rect: RECT,
    pub tray_left: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ButtonResult {
    pub query: ButtonQuery,
    /// `None` when no button was found or UI Automation failed.
    pub buttons: Option<Buttons>,
}

/// How long a request may stay in flight with no result before the
/// coalescer forgets it, so a lost notify message cannot stop searches.
const IN_FLIGHT_TIMEOUT: Duration = Duration::from_secs(10);

/// At most one request in flight and one pending; a newer pending request
/// replaces an older one.
#[derive(Debug)]
struct Coalescer<T> {
    /// When the in-flight request was sent; `None` when idle.
    in_flight_since: Option<Instant>,
    pending: Option<T>,
}

impl<T> Default for Coalescer<T> {
    fn default() -> Self {
        Coalescer {
            in_flight_since: None,
            pending: None,
        }
    }
}

impl<T> Coalescer<T> {
    /// Returns the request to send now, or `None` if it was parked. A request
    /// in flight for [`IN_FLIGHT_TIMEOUT`] counts as lost.
    fn request(&mut self, q: T, now: Instant) -> Option<T> {
        match self.in_flight_since {
            Some(t) if now.saturating_duration_since(t) < IN_FLIGHT_TIMEOUT => {
                self.pending = Some(q);
                None
            }
            stuck => {
                if stuck.is_some() {
                    log::debug!(
                        "no UI Automation result within {IN_FLIGHT_TIMEOUT:?}; sending again"
                    );
                }
                self.pending = None;
                self.in_flight_since = Some(now);
                Some(q)
            }
        }
    }

    /// The in-flight request finished. Returns the pending one to send next.
    fn complete(&mut self, now: Instant) -> Option<T> {
        let next = self.pending.take();
        self.in_flight_since = next.as_ref().map(|_| now);
        next
    }
}

/// The strip thread's handle on the worker.
pub struct UiaWorker {
    tx: Option<Sender<ButtonQuery>>,
    slot: Arc<Mutex<Option<ButtonResult>>>,
    queue: Coalescer<ButtonQuery>,
}

impl UiaWorker {
    /// Starts the worker. `notify` runs on the worker after each result is
    /// stored; it must not block (post a message).
    pub fn start(notify: impl Fn() + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let slot = Arc::new(Mutex::new(None));
        let worker_slot = Arc::clone(&slot);
        let spawned = std::thread::Builder::new()
            .name("perchbar-uia".into())
            .spawn(move || worker(rx, worker_slot, notify));
        if let Err(e) = spawned {
            log::warn!("cannot start the UI Automation worker: {e}");
        }
        UiaWorker {
            tx: Some(tx),
            slot,
            queue: Coalescer::default(),
        }
    }

    /// A handle with no worker behind it: the test receives the requests and
    /// stores the results itself.
    #[cfg(test)]
    pub fn detached() -> (
        Self,
        Receiver<ButtonQuery>,
        Arc<Mutex<Option<ButtonResult>>>,
    ) {
        let (tx, rx) = channel();
        let slot = Arc::new(Mutex::new(None));
        let worker = UiaWorker {
            tx: Some(tx),
            slot: Arc::clone(&slot),
            queue: Coalescer::default(),
        };
        (worker, rx, slot)
    }

    /// Asks for a search; coalesced with any search already running.
    pub fn request(&mut self, q: ButtonQuery) {
        if let Some(q) = self.queue.request(q, Instant::now()) {
            self.send(q);
        }
    }

    fn send(&mut self, q: ButtonQuery) {
        let sent = self.tx.as_ref().is_some_and(|tx| tx.send(q).is_ok());
        if !sent {
            // The worker is gone; nothing will ever complete.
            self.queue = Coalescer::default();
        }
    }

    /// Takes the finished result (call when notified) and sends the pending
    /// request, if any.
    pub fn take_result(&mut self) -> Option<ButtonResult> {
        let result = self.slot.lock().unwrap_or_else(|p| p.into_inner()).take();
        if result.is_some() {
            if let Some(next) = self.queue.complete(Instant::now()) {
                self.send(next);
            }
        }
        result
    }

    /// Stops the worker once its current search ends. Does not wait for it:
    /// a search can take up to the UI Automation timeouts.
    pub fn shutdown(&mut self) {
        self.tx = None;
    }
}

fn worker(rx: Receiver<ButtonQuery>, slot: Arc<Mutex<Option<ButtonResult>>>, notify: impl Fn()) {
    // Button rects must be in the same physical pixels as the taskbar rect
    // the strip thread (per-monitor v2) reads.
    // SAFETY: thread-level setting with a constant argument.
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if previous.0.is_null() {
        log::warn!("cannot make the UI Automation worker per-monitor DPI aware");
    }
    // SAFETY: thread-level COM setup, paired with CoUninitialize below.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if let Err(e) = com.ok() {
        log::warn!("UI Automation worker: COM init failed: {e}");
    }
    let uia = match Uia::new() {
        Ok(u) => Some(u),
        Err(e) => {
            log::warn!("UI Automation unavailable: {e}");
            None
        }
    };
    while let Ok(q) = rx.recv() {
        let buttons = uia.as_ref().and_then(|u| u.buttons(&q));
        *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(ButtonResult { query: q, buttons });
        notify();
    }
    drop(uia);
    if com.is_ok() {
        // SAFETY: pairs the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
}

/// The cached UI Automation client.
struct Uia {
    automation: IUIAutomation,
    is_button: IUIAutomationCondition,
    cache: IUIAutomationCacheRequest,
}

impl Uia {
    fn new() -> windows::core::Result<Self> {
        // SAFETY: COM is initialized on the worker thread.
        unsafe {
            // CUIAutomation8 implements IUIAutomation2 (timeouts); the older
            // CUIAutomation class does not.
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            match automation.cast::<IUIAutomation2>() {
                Ok(a2) => {
                    if let Err(e) = a2.SetConnectionTimeout(UIA_CONNECTION_TIMEOUT_MS) {
                        log::warn!("cannot set the UI Automation connection timeout: {e}");
                    }
                    if let Err(e) = a2.SetTransactionTimeout(UIA_TRANSACTION_TIMEOUT_MS) {
                        log::warn!("cannot set the UI Automation transaction timeout: {e}");
                    }
                }
                Err(e) => log::warn!("UI Automation has no IUIAutomation2, no timeouts: {e}"),
            }
            let is_button = automation.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_ButtonControlTypeId.0),
            )?;
            let cache = automation.CreateCacheRequest()?;
            cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
            cache.AddProperty(UIA_AutomationIdPropertyId)?;
            Ok(Uia {
                automation,
                is_button,
                cache,
            })
        }
    }

    fn buttons(&self, q: &ButtonQuery) -> Option<Buttons> {
        let started = Instant::now();
        let result = self.search(q);
        let took = started.elapsed().as_millis();
        if took > UIA_SLOW_MS {
            log::debug!("taskbar button search took {took} ms");
        }
        match result {
            Ok(r) => r,
            Err(e) => {
                log::debug!("taskbar button search failed: {e}");
                None
            }
        }
    }

    fn search(&self, q: &ButtonQuery) -> windows::core::Result<Option<Buttons>> {
        let mut rects = Vec::new();
        let mut last_err = None;
        for child in searchable_children(HWND(q.taskbar as _)) {
            // SAFETY: COM calls on live interfaces owned by this thread.
            let found = unsafe {
                self.automation.ElementFromHandle(child).and_then(|root| {
                    root.FindAllBuildCache(TreeScope_Descendants, &self.is_button, &self.cache)
                })
            };
            let all = match found {
                Ok(a) => a,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            // SAFETY: as above.
            let len = unsafe { all.Length() }.unwrap_or(0);
            for i in 0..len {
                // SAFETY: as above; `i` is in range.
                let found = unsafe {
                    all.GetElement(i).and_then(|e| {
                        let is_start = e.CachedAutomationId().is_ok_and(|id| id == START_ID);
                        let rect = e.CachedBoundingRectangle()?;
                        Ok((placement::along(&rect, q.vertical), is_start))
                    })
                };
                if let Ok(b) = found {
                    rects.push(b);
                }
            }
        }
        let mut found = summary(&rects, &q.taskbar_rect, q.tray_left);
        if let Some(b) = &mut found {
            b.vertical = q.vertical;
        }
        outcome(found, last_err)
    }
}

/// What a search is worth when some windows gave `err`. Without Start it says
/// too little to replace an earlier result.
fn outcome<E>(found: Option<Buttons>, err: Option<E>) -> Result<Option<Buttons>, E> {
    match (found, err) {
        (Some(b), Some(_)) if b.start_left.is_some() => Ok(Some(b)),
        (_, Some(e)) => Err(e),
        (r, None) => Ok(r),
    }
}

/// What the strip needs to know about the button rects, each with whether it
/// is Start. Counted as buttons: not empty, inside the taskbar, left of the
/// tray (the tray and its descendants sit at or right of its left edge), and
/// not wider than half the taskbar (a "button" that wide is a container, not
/// a taskbar button). `None` when there are none.
fn summary(rects: &[(RECT, bool)], taskbar: &RECT, tray_left: i32) -> Option<Buttons> {
    let max_width = (taskbar.right - taskbar.left) / 2;
    let buttons: Vec<_> = rects
        .iter()
        .filter(|(r, _)| {
            let w = r.right - r.left;
            w > 0
                && w <= max_width
                && r.left >= taskbar.left
                && r.right <= taskbar.right
                && r.left < tray_left
                && r.top < taskbar.bottom
                && r.bottom > taskbar.top
        })
        .collect();
    let start = buttons.iter().find(|(_, is_start)| *is_start);
    let start_left = start.map(|(r, _)| r.left);
    Some(Buttons {
        vertical: false,
        right: buttons.iter().map(|(r, _)| r.right).max()?,
        start_left,
        before_start: buttons
            .iter()
            .map(|(r, _)| *r)
            .filter(|r| start_left.is_some_and(|s| r.right <= s))
            .collect(),
    })
}

/// Explorer's own visible windows on the taskbar, minus the tray. Searching
/// these one by one, instead of the taskbar itself, keeps UI Automation away
/// from our own strip window (and the worker away from the strip thread),
/// which would otherwise be asked for its provider. It also skips other
/// apps' widgets: their buttons are not app buttons.
fn searchable_children(taskbar: HWND) -> Vec<HWND> {
    let explorer = placement::window_pid(taskbar);
    let tray = placement::tray_hwnd(taskbar);
    placement::visible_children(taskbar)
        .into_iter()
        .filter(|&(child, pid)| pid == explorer && Some(child) != tray)
        .map(|(child, _)| child)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, right: i32) -> RECT {
        RECT {
            left,
            top: 1032,
            right,
            bottom: 1080,
        }
    }

    #[test]
    fn coalescer_keeps_one_in_flight_and_the_newest_pending() {
        let now = Instant::now();
        let mut c = Coalescer::default();
        assert_eq!(c.request(1, now), Some(1));
        assert_eq!(c.request(2, now), None);
        assert_eq!(c.request(3, now), None);
        assert_eq!(c.complete(now), Some(3));
        assert_eq!(c.complete(now), None);
        // Idle again: the next request goes straight out.
        assert_eq!(c.request(4, now), Some(4));
        assert_eq!(c.complete(now), None);
    }

    #[test]
    fn coalescer_forgets_a_request_with_no_result_after_the_timeout() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut c = Coalescer::default();
        assert_eq!(c.request(1, at(0)), Some(1));
        // Still waiting just before the timeout: parked.
        assert_eq!(c.request(2, at(9_999)), None);
        // The notify message was lost: after 10 s the next request goes out.
        assert_eq!(c.request(3, at(10_000)), Some(3));
        // The timeout restarts from the new send.
        assert_eq!(c.request(4, at(19_000)), None);
        assert_eq!(c.complete(at(19_500)), Some(4));
        assert_eq!(c.complete(at(19_600)), None);
        assert_eq!(c.request(5, at(19_700)), Some(5));
    }

    fn plain(rects: &[RECT]) -> Vec<(RECT, bool)> {
        rects.iter().map(|&r| (r, false)).collect()
    }

    #[test]
    fn start_and_the_buttons_before_it_are_found() {
        let tb = rect(0, 1920);
        let (weather, start, app) = (rect(0, 150), rect(800, 848), rect(848, 896));
        let found = summary(&[(weather, false), (start, true), (app, false)], &tb, 1700);
        let want = Buttons {
            vertical: false,
            right: 896,
            start_left: Some(800),
            before_start: vec![weather],
        };
        assert_eq!(found, Some(want));
        let no_start = summary(&plain(&[weather, app]), &tb, 1700).unwrap();
        assert_eq!((no_start.start_left, no_start.before_start), (None, vec![]));
    }

    #[test]
    fn a_search_that_missed_start_because_of_an_error_failed() {
        let found = |start_left| Buttons {
            vertical: false,
            right: 896,
            start_left,
            before_start: Vec::new(),
        };
        assert!(outcome(Some(found(None)), Some("hung")).is_err());
        assert!(outcome(None, Some("hung")).is_err());
        assert!(outcome(Some(found(Some(800))), Some("hung")).is_ok());
        assert!(outcome(Some(found(None)), None::<&str>).is_ok());
    }

    #[test]
    fn buttons_from_before_the_taskbar_moved_do_not_count() {
        // Still at the left edge of the screen; the taskbar is at the bottom.
        let old = RECT {
            left: 0,
            top: 707,
            right: 72,
            bottom: 757,
        };
        assert_eq!(summary(&[(old, true)], &rect(0, 1920), 1700), None);
    }

    #[test]
    fn button_edge_skips_wide_empty_outside_and_tray_rects() {
        let tb = rect(0, 1920);
        let rects = [
            rect(900, 950),
            rect(950, 1000),
            // A container wider than half the taskbar.
            rect(100, 1500),
            // Empty.
            rect(1200, 1200),
            // Outside the taskbar.
            rect(1900, 1960),
            // In the tray.
            rect(1720, 1760),
        ];
        assert_eq!(summary(&plain(&rects), &tb, 1700).unwrap().right, 1000);
        assert_eq!(summary(&[], &tb, 1700), None);
        assert_eq!(summary(&plain(&[rect(100, 1500)]), &tb, 1700), None);
    }
}
