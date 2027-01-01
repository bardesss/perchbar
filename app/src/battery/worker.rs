//! Keeps the list of devices, on a thread of its own.
//!
//! Only this thread asks Windows, so a call that hangs holds up nothing else:
//! the widgets then get the last list, and none once that is too old.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use super::levels::{self, Entry};
use super::{Battery, Device};

/// What the thread asks of Windows. Tests have their own.
pub trait System {
    fn entries(&self) -> Result<Vec<Entry>, String>;
    /// Calls `changed` after every change, until the result is dropped.
    fn watch(&self, changed: Box<dyn Fn() + Send + Sync>) -> Result<Box<dyn Watch>, String>;
}

pub trait Watch {
    /// Whether it still tells of changes.
    fn works(&self) -> bool;
}

#[derive(Clone, Copy)]
pub struct Times {
    /// How often to look without a sign of a change.
    pub every: Duration,
    /// How long to wait for the other changes that come with one: a device
    /// that connects changes many entries.
    pub settle: Duration,
    /// A list older than this counts for nothing.
    pub old: Duration,
}

impl Default for Times {
    fn default() -> Times {
        Times {
            every: Duration::from_secs(60),
            settle: Duration::from_millis(300),
            old: Duration::from_secs(180),
        }
    }
}

enum Msg {
    Listen(bool),
    Changed,
}

/// The last list, and when it was read.
#[derive(Default)]
struct Last {
    devices: Vec<Device>,
    read: Option<Instant>,
}

impl Last {
    /// The devices, or none when the list is older than `old`.
    fn current(&self, old: Duration) -> &[Device] {
        match self.read {
            Some(at) if at.elapsed() < old => &self.devices,
            _ => &[],
        }
    }
}

#[derive(Default)]
struct Shared {
    last: Mutex<Last>,
    listening: AtomicBool,
}

impl Shared {
    fn last(&self) -> MutexGuard<'_, Last> {
        self.last.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether widgets now get another list than just before.
    fn replace(&self, devices: Vec<Device>, old: Duration) -> bool {
        let mut last = self.last();
        let other = last.current(old) != devices;
        *last = Last {
            devices,
            read: Some(Instant::now()),
        };
        other
    }
}

/// The thread ends when this is dropped; nothing waits for that.
pub struct Worker {
    shared: Arc<Shared>,
    tx: Arc<Sender<Msg>>,
    old: Duration,
}

impl Worker {
    /// `system` is made on the thread, and `changed` runs on it after every
    /// change in the list.
    pub fn start<S: System>(
        times: Times,
        system: impl FnOnce() -> S + Send + 'static,
        changed: impl Fn() + Send + 'static,
    ) -> Arc<Worker> {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = mpsc::channel();
        let theirs = shared.clone();
        let tx = Arc::new(tx);
        // Weak, so the thread does not keep itself alive.
        let own = Arc::downgrade(&tx);
        let spawned = std::thread::Builder::new()
            .name("battery".into())
            .spawn(move || run(&rx, &own, &system(), &theirs, times, &changed));
        if let Err(e) = spawned {
            log::warn!("cannot start the battery thread: {e}");
        }
        Arc::new(Worker {
            shared,
            tx,
            old: times.old,
        })
    }
}

impl Battery for Worker {
    fn listen(&self, on: bool) {
        self.shared.listening.store(on, Ordering::Release);
        // Fails only without the thread, and then there are no devices.
        let _ = self.tx.send(Msg::Listen(on));
    }

    fn devices(&self) -> Vec<Device> {
        if !self.shared.listening.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.shared.last().current(self.old).to_vec()
    }
}

fn run(
    rx: &Receiver<Msg>,
    tx: &Weak<Sender<Msg>>,
    system: &dyn System,
    shared: &Shared,
    times: Times,
    changed: &dyn Fn(),
) {
    let mut watch: Option<Box<dyn Watch>> = None;
    let mut tried: Option<Instant> = None;
    let mut on = false;
    let mut failed = false;
    loop {
        let msg = match on {
            true => rx.recv_timeout(times.every),
            false => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match msg {
            Ok(Msg::Listen(listen)) => on = listen,
            Ok(Msg::Changed) => {
                std::thread::sleep(times.settle);
                // The reading below answers all of these too.
                for msg in rx.try_iter() {
                    if let Msg::Listen(listen) = msg {
                        on = listen;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if !on {
            watch = None;
            tried = None;
            *shared.last() = Last::default();
            continue;
        }
        // Not more often: a new watch tells of every device, which would
        // bring the next start right away when Windows keeps stopping it.
        let may_try = tried.is_none_or(|at| at.elapsed() >= times.every);
        if may_try && !watch.as_ref().is_some_and(|w| w.works()) {
            // First the old one goes.
            drop(watch.take());
            watch = listen(system, tx);
            tried = Some(Instant::now());
        }
        // After the start of the watch, so no change falls in between.
        let devices = system.entries().map(|entries| levels::devices(&entries));
        if let Err(e) = &devices {
            if !failed {
                log::warn!("cannot read the battery of devices: {e}");
            }
        }
        failed = devices.is_err();
        if shared.replace(devices.unwrap_or_default(), times.old) {
            changed();
        }
    }
}

/// None when Windows refuses; then the thread still looks every so often.
fn listen(system: &dyn System, tx: &Weak<Sender<Msg>>) -> Option<Box<dyn Watch>> {
    let tx = tx.clone();
    let tell = move || {
        if let Some(tx) = tx.upgrade() {
            let _ = tx.send(Msg::Changed);
        }
    };
    system
        .watch(Box::new(tell))
        .inspect_err(|e| log::debug!("cannot listen to Bluetooth devices: {e}"))
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battery::Kind;

    const SOON: Duration = Duration::from_secs(5);

    /// What the fake Windows does now.
    #[derive(Default)]
    struct State {
        entries: Vec<Entry>,
        fails: bool,
        /// Reading waits while this is set.
        hangs: bool,
        reads: usize,
        /// Of the watches that are not dropped yet.
        watches: Vec<(usize, Arc<dyn Fn() + Send + Sync>)>,
        made: usize,
        /// The watches say that they stopped.
        broken: bool,
        no_watch: bool,
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<State>>);

    impl Fake {
        fn state(&self) -> MutexGuard<'_, State> {
            self.0.lock().unwrap()
        }

        fn set(&self, devices: &[(&str, u8)]) {
            let entry = |(i, (name, level)): (usize, &(&str, u8))| Entry {
                container: vec![i as u8],
                name: Some(name.to_string()),
                category: Some("Input.Mouse".into()),
                le: true,
                connected: true,
                level: Some(*level),
            };
            self.state().entries = devices.iter().enumerate().map(entry).collect();
        }

        /// Windows tells that something changed.
        fn tell(&self) {
            let all: Vec<_> = self.state().watches.iter().map(|w| w.1.clone()).collect();
            all.iter().for_each(|f| f());
        }
    }

    struct FakeWatch(Fake, usize);

    impl Watch for FakeWatch {
        fn works(&self) -> bool {
            !self.0.state().broken
        }
    }

    impl Drop for FakeWatch {
        fn drop(&mut self) {
            self.0.state().watches.retain(|(n, _)| *n != self.1);
        }
    }

    impl System for Fake {
        fn entries(&self) -> Result<Vec<Entry>, String> {
            self.state().reads += 1;
            while self.state().hangs {
                std::thread::sleep(Duration::from_millis(2));
            }
            let state = self.state();
            match state.fails {
                true => Err("no".into()),
                false => Ok(state.entries.clone()),
            }
        }

        fn watch(&self, changed: Box<dyn Fn() + Send + Sync>) -> Result<Box<dyn Watch>, String> {
            let mut state = self.state();
            if state.no_watch {
                return Err("no".into());
            }
            state.made += 1;
            let n = state.made;
            state.watches.push((n, Arc::from(changed)));
            drop(state);
            Ok(Box::new(FakeWatch(self.clone(), n)))
        }
    }

    struct Rig {
        system: Fake,
        worker: Arc<Worker>,
        changes: Receiver<()>,
    }

    /// Never looks by itself, unless a test says so.
    const ASKED: Times = Times {
        every: Duration::from_secs(3600),
        settle: Duration::from_millis(20),
        old: Duration::from_secs(3600),
    };

    fn rig(times: Times, devices: &[(&str, u8)]) -> Rig {
        let system = Fake::default();
        system.set(devices);
        let (tx, changes) = mpsc::channel();
        let theirs = system.clone();
        let worker = Worker::start(times, move || theirs, move || tx.send(()).unwrap_or(()));
        Rig {
            system,
            worker,
            changes,
        }
    }

    impl Rig {
        fn changed(&self) {
            self.changes.recv_timeout(SOON).expect("a change");
        }

        fn quiet(&self) {
            let more = self.changes.recv_timeout(Duration::from_millis(150));
            assert!(more.is_err(), "no change expected");
        }

        fn shown(&self) -> Vec<(String, u8)> {
            let list = self.worker.devices().into_iter();
            list.map(|d| (d.name, d.level)).collect()
        }
    }

    fn until(what: impl Fn() -> bool) {
        let end = Instant::now() + SOON;
        while !what() {
            assert!(Instant::now() < end, "it did not happen");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn want(devices: &[(&str, u8)]) -> Vec<(String, u8)> {
        devices.iter().map(|(n, l)| (n.to_string(), *l)).collect()
    }

    #[test]
    fn asks_nothing_until_a_widget_listens() {
        let rig = rig(ASKED, &[("Mouse", 60)]);
        rig.quiet();
        assert!(rig.shown().is_empty());
        assert_eq!(rig.system.state().reads, 0);
        rig.worker.listen(true);
        rig.changed();
        assert_eq!(rig.shown(), want(&[("Mouse", 60)]));
        assert!(rig.worker.devices()[0].kind == Kind::Mouse);
    }

    #[test]
    fn follows_devices_and_levels() {
        let rig = rig(ASKED, &[("Mouse", 60)]);
        rig.worker.listen(true);
        rig.changed();
        for devices in [
            &[("Mouse", 59)][..],
            &[("Headset", 100), ("Mouse", 59)],
            &[("Headset", 100)],
            &[],
        ] {
            rig.system.set(devices);
            rig.system.tell();
            rig.changed();
            assert_eq!(rig.shown(), want(devices));
        }
        // A sign of a change that is not one for the widgets.
        rig.system.tell();
        rig.quiet();
    }

    #[test]
    fn many_changes_at_once_are_one_reading() {
        let settle = Duration::from_millis(500);
        let rig = rig(Times { settle, ..ASKED }, &[("Mouse", 60)]);
        rig.worker.listen(true);
        rig.changed();
        rig.system.set(&[("Mouse", 50)]);
        for _ in 0..30 {
            rig.system.tell();
        }
        rig.changed();
        assert!(rig.changes.recv_timeout(settle * 2).is_err());
        assert_eq!(rig.system.state().reads, 2);
    }

    #[test]
    fn a_watch_that_keeps_stopping_is_not_started_all_the_time() {
        let rig = rig(ASKED, &[("Mouse", 60)]);
        rig.system.state().broken = true;
        rig.worker.listen(true);
        rig.changed();
        for level in [50, 40, 30] {
            rig.system.set(&[("Mouse", level)]);
            rig.system.tell();
            rig.changed();
        }
        assert_eq!(rig.system.state().made, 1);
        // Another start is for a widget that just came.
        rig.worker.listen(false);
        until(|| rig.system.state().watches.is_empty());
        rig.worker.listen(true);
        rig.changed();
        assert_eq!(rig.system.state().made, 2);
    }

    #[test]
    fn looks_by_itself_when_windows_says_nothing() {
        let every = Duration::from_millis(20);
        let rig = rig(Times { every, ..ASKED }, &[("Mouse", 60)]);
        rig.system.state().no_watch = true;
        rig.worker.listen(true);
        rig.changed();
        rig.system.set(&[("Mouse", 10)]);
        rig.changed();
        assert_eq!(rig.shown(), want(&[("Mouse", 10)]));
        // It tries to listen again too.
        rig.system.state().no_watch = false;
        until(|| rig.system.state().made == 1);
        rig.system.state().broken = true;
        until(|| rig.system.state().made > 1);
    }

    #[test]
    fn stops_when_no_widget_listens() {
        let every = Duration::from_millis(20);
        let rig = rig(Times { every, ..ASKED }, &[("Mouse", 60)]);
        rig.worker.listen(true);
        rig.changed();
        rig.worker.listen(false);
        assert!(rig.shown().is_empty(), "at once");
        until(|| rig.system.state().watches.is_empty());
        let reads = rig.system.state().reads;
        rig.quiet();
        assert_eq!(rig.system.state().reads, reads);
        rig.worker.listen(true);
        rig.changed();
        assert_eq!(rig.shown(), want(&[("Mouse", 60)]));
    }

    #[test]
    fn a_failure_gives_no_devices_and_passes() {
        let rig = rig(ASKED, &[("Mouse", 60)]);
        rig.worker.listen(true);
        rig.changed();
        rig.system.state().fails = true;
        rig.system.tell();
        rig.changed();
        assert!(rig.shown().is_empty());
        rig.system.state().fails = false;
        rig.system.tell();
        rig.changed();
        assert_eq!(rig.shown(), want(&[("Mouse", 60)]));
    }

    #[test]
    fn a_call_that_hangs_holds_up_nobody() {
        let old = Duration::from_secs(2);
        let rig = rig(Times { old, ..ASKED }, &[("Mouse", 60)]);
        rig.worker.listen(true);
        rig.changed();
        rig.system.state().hangs = true;
        rig.system.tell();
        until(|| rig.system.state().reads == 2);
        // These return while the call still hangs.
        rig.worker.listen(true);
        rig.shown();
        // An old level is worse than none.
        until(|| rig.shown().is_empty());
        rig.system.state().hangs = false;
        // The same devices, but the widgets had none by now.
        rig.changed();
        assert_eq!(rig.shown(), want(&[("Mouse", 60)]));
    }

    #[test]
    fn the_thread_ends_with_the_worker() {
        let rig = rig(ASKED, &[("Mouse", 60)]);
        rig.worker.listen(true);
        rig.changed();
        let Rig {
            system,
            worker,
            changes,
        } = rig;
        drop(worker);
        // The thread owns the other end of this.
        assert_eq!(
            changes.recv_timeout(SOON),
            Err(RecvTimeoutError::Disconnected)
        );
        assert!(system.state().watches.is_empty());
    }
}
