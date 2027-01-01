//! The taskbar strip: model, layout, rendering and the window that shows it.

pub mod covers;
mod flyout;
pub mod icons;
pub mod image;
pub mod layout;
pub mod model;
pub mod motion;
pub mod placement;
pub mod render;
pub mod theme;
mod uia;
mod window;

use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::thread::JoinHandle;

use crate::link::View;
use crate::scheduler::SchedulerHandle;
use covers::Covers;
use model::StripModel;
use placement::Place;

pub enum StripEvent {
    Model(StripModel),
    /// Where the strip goes from now on.
    Place(Place),
    /// Whether widgets that rotate get dots.
    Dots(bool),
    /// The newer version of Perchbar there is, for the menu.
    Update(Option<String>),
    Quit,
}

/// The covers of what is playing. The strip redraws when one is ready.
pub fn covers() -> Arc<Covers> {
    Covers::new(Arc::new(window::image_ready))
}

/// Starts the strip thread. Send events on the channel's sender, then call
/// [`wake`] so the thread notices them. `on_quit` runs on the strip thread
/// when the user picks "Quit Perchbar", before the strip tears down.
/// `on_open_settings` runs on the strip thread to open the settings window,
/// focused on an instance or not; it must return at once, since the strip
/// never waits on anything. `covers` is what [`covers`] gave.
pub fn spawn(
    rx: Receiver<StripEvent>,
    sched: SchedulerHandle,
    covers: Arc<Covers>,
    on_quit: impl FnOnce() + Send + 'static,
    on_open_settings: impl Fn(Option<String>) + Send + Sync + 'static,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("perchbar-strip".into())
        .spawn(move || {
            window::run(
                rx,
                sched,
                covers,
                Box::new(on_quit),
                Box::new(on_open_settings),
            )
        })
        .expect("cannot spawn the strip thread")
}

/// Asks the Perchbar that is already running to open its settings window, at
/// `view` if there is one. Returns false when it cannot be reached.
pub fn open_running_settings(view: Option<View>) -> bool {
    window::open_running_settings(view)
}

/// Wakes the strip thread to read its channel. Never blocks, so it is safe
/// to call from the scheduler's publish callback.
pub fn wake() {
    window::wake();
}

/// Everything a drawn frame depends on; the strip redraws only when it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RenderKey {
    pub generation: u64,
    /// Whether slots that rotate get dots.
    pub dots: bool,
    /// Sorted (slot id, shown member).
    pub groups: Vec<(String, usize)>,
    /// Sorted (instance id, shown frame).
    pub frames: Vec<(String, usize)>,
    /// (instance id, pixels) of what moves by itself, see [`motion::Moment`].
    pub moving: Vec<(String, Vec<i32>)>,
    pub hover: Option<String>,
    /// The button under the pointer, unless it is disabled.
    pub button: Option<layout::ButtonMark>,
    pub dark: bool,
    pub dpi: u32,
    /// The taskbar is on the left or right edge of the screen.
    pub vertical: bool,
    /// How thick the taskbar is, in pixels.
    pub height: i32,
    /// Available length along the taskbar in pixels.
    pub available: i32,
}
