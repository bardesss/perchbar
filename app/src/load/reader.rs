//! Reads the load when a widget asks, apart from the taskbar and the other
//! widgets: one reading at a time, on a thread that may block.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use super::meter::{self, GraphicsMeter, Meter, System, Thermometer};
use super::{Graphics, Load, Read, ReadGraphics, ReadTemperature, Reading};

#[derive(Debug, Clone, Copy)]
pub struct Times {
    pub meter: meter::Times,
    /// Widgets that ask this soon after each other get the same reading.
    pub share: Duration,
    /// How long a reading may take.
    pub patience: Duration,
}

impl Default for Times {
    fn default() -> Times {
        Times {
            meter: meter::Times::default(),
            share: Duration::from_secs(1),
            patience: Duration::from_millis(1500),
        }
    }
}

/// A reading that runs, or the last one.
struct Current<T> {
    started: Instant,
    /// `None` until it is done. Closed without a value when it panicked.
    result: watch::Receiver<Option<T>>,
}

/// One kind of reading. The kinds do not wait for each other.
struct Kind<M, T> {
    /// Held during a reading, so there is never more than one.
    meter: Mutex<M>,
    current: Mutex<Option<Current<T>>>,
}

impl<M: Default, T> Default for Kind<M, T> {
    fn default() -> Kind<M, T> {
        Kind {
            meter: Mutex::default(),
            current: Mutex::default(),
        }
    }
}

struct Inner<S> {
    system: S,
    times: Times,
    all: Kind<Meter, Reading>,
    graphics: Kind<GraphicsMeter, Option<Graphics>>,
    temperature: Kind<Thermometer, Option<f64>>,
}

pub struct Reader<S>(Arc<Inner<S>>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl<S: System + 'static> Reader<S> {
    pub fn new(system: S, times: Times) -> Reader<S> {
        Reader(Arc::new(Inner {
            system,
            times,
            all: Kind::default(),
            graphics: Kind::default(),
            temperature: Kind::default(),
        }))
    }
}

impl<S: System + 'static> Inner<S> {
    /// Waits for the reading that runs, gives one that is recent enough, or
    /// else takes a new one with `read`. Without an answer in time it is the
    /// default. Call from inside a runtime.
    async fn ask<M, T>(
        self: Arc<Self>,
        kind: fn(&Inner<S>) -> &Kind<M, T>,
        read: fn(&mut M, &S, meter::Times) -> T,
    ) -> T
    where
        M: 'static,
        T: Clone + Default + Send + Sync + 'static,
        Kind<M, T>: Sync,
        S: Send + Sync,
    {
        let (started, mut result) = self.clone().current(kind, read);
        let left = self.times.patience.saturating_sub(started.elapsed());
        let done = tokio::time::timeout(left, result.wait_for(Option::is_some)).await;
        match done {
            Ok(Ok(reading)) => reading.clone().unwrap_or_default(),
            Ok(Err(_)) | Err(_) => T::default(),
        }
    }

    /// The reading to wait for, and when it started.
    fn current<M, T>(
        self: Arc<Self>,
        kind: fn(&Inner<S>) -> &Kind<M, T>,
        read: fn(&mut M, &S, meter::Times) -> T,
    ) -> (Instant, watch::Receiver<Option<T>>)
    where
        M: 'static,
        T: Send + Sync + 'static,
        Kind<M, T>: Sync,
    {
        let mut current = lock(&kind(&self).current);
        if let Some(c) = &*current {
            let done = c.result.borrow().is_some();
            let runs = !done && c.result.has_changed().is_ok();
            if runs || (done && c.started.elapsed() < self.times.share) {
                return (c.started, c.result.clone());
            }
        }
        let (tx, result) = watch::channel(None);
        let started = Instant::now();
        *current = Some(Current {
            started,
            result: result.clone(),
        });
        drop(current);
        tokio::task::spawn_blocking(move || {
            let mut meter = lock(&kind(&self).meter);
            let reading = read(&mut meter, &self.system, self.times.meter);
            drop(meter);
            let _ = tx.send(Some(reading));
        });
        (started, result)
    }
}

impl<S: System + 'static> Load for Reader<S> {
    fn read(&self) -> Read {
        let read = |m: &mut Meter, s: &S, t| m.read(s, t);
        Box::pin(self.0.clone().ask(|i| &i.all, read))
    }

    fn graphics(&self) -> ReadGraphics {
        let read = |m: &mut GraphicsMeter, s: &S, t| m.read(s, t);
        Box::pin(self.0.clone().ask(|i| &i.graphics, read))
    }

    fn graphics_temperature(&self) -> ReadTemperature {
        let read = |m: &mut Thermometer, s: &S, _| m.read(s);
        Box::pin(self.0.clone().ask(|i| &i.temperature, read))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::load::meter::{Part, Parts, Traffic, Worked};
    use crate::load::Memory;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A PC without a network. Reads of its memory are counted, and wait
    /// while `hangs` is set.
    #[derive(Default)]
    struct State {
        reads: AtomicUsize,
        graphics_reads: AtomicUsize,
        temperature_reads: AtomicUsize,
        hangs: AtomicBool,
        panics: AtomicBool,
    }

    struct Fake(Arc<State>);

    impl System for Fake {
        fn cpu(&self) -> Result<Worked, String> {
            Err("none".into())
        }
        fn memory(&self) -> Result<Memory, String> {
            self.0.reads.fetch_add(1, Ordering::SeqCst);
            while self.0.hangs.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!self.0.panics.load(Ordering::SeqCst), "on purpose");
            Ok(Memory { used: 1, total: 2 })
        }
        fn adapters(&self) -> Result<Vec<u64>, String> {
            Ok(Vec::new())
        }
        fn traffic(&self, _adapter: u64) -> Option<Traffic> {
            None
        }
        fn disks(&self) -> Result<BTreeMap<u32, Worked>, String> {
            Ok(BTreeMap::new())
        }
        fn graphics(&self) -> Result<Parts, String> {
            self.0.graphics_reads.fetch_add(1, Ordering::SeqCst);
            let part = Part {
                name: "3d".into(),
                user: "1".into(),
            };
            Ok(Parts {
                at: Instant::now(),
                worked: BTreeMap::from([(part, 7)]),
            })
        }
        fn graphics_temperature(&self) -> Result<Option<f64>, String> {
            self.0.temperature_reads.fetch_add(1, Ordering::SeqCst);
            Ok(Some(54.0))
        }
    }

    fn reader(share: Duration) -> (Reader<Fake>, Arc<State>) {
        let times = Times {
            meter: meter::Times {
                first: Duration::from_millis(5),
                ..Default::default()
            },
            share,
            patience: Duration::from_millis(200),
        };
        let state = Arc::new(State::default());
        (Reader::new(Fake(state.clone()), times), state)
    }

    const LONG: Duration = Duration::from_secs(60);

    #[tokio::test]
    async fn nothing_is_read_until_a_widget_asks() {
        let (reader, state) = reader(Duration::ZERO);
        // Also not by a question that nobody waits for.
        drop(reader.read());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(state.reads.load(Ordering::SeqCst), 0);
        assert!(reader.read().await.memory.is_some());
        let after = state.reads.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(state.reads.load(Ordering::SeqCst), after);
    }

    #[tokio::test]
    async fn widgets_that_ask_together_share_a_reading() {
        let (reader, state) = reader(LONG);
        let (a, b) = tokio::join!(reader.read(), reader.read());
        assert!(a.memory.is_some());
        assert_eq!(a, b);
        assert_eq!(reader.read().await, a);
        assert_eq!(state.reads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn an_old_reading_is_not_shared() {
        let (reader, state) = reader(Duration::ZERO);
        reader.read().await;
        reader.read().await;
        assert_eq!(state.reads.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn windows_that_hangs_is_waited_for_once() {
        let (reader, state) = reader(LONG);
        state.hangs.store(true, Ordering::SeqCst);
        let start = Instant::now();
        assert_eq!(reader.read().await, Reading::default());
        assert!(start.elapsed() >= Duration::from_millis(190));
        // The next ones get an answer at once, and start no second reading.
        let again = Instant::now();
        for _ in 0..5 {
            assert_eq!(reader.read().await, Reading::default());
        }
        assert!(again.elapsed() < Duration::from_millis(150));
        assert_eq!(state.reads.load(Ordering::SeqCst), 1);

        state.hangs.store(false, Ordering::SeqCst);
        for _ in 0..500 {
            if reader.read().await.memory.is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no reading after Windows answers again");
    }

    #[tokio::test]
    async fn a_reading_that_panics_is_not_the_last() {
        let (reader, state) = reader(LONG);
        state.panics.store(true, Ordering::SeqCst);
        assert_eq!(reader.read().await, Reading::default());
        state.panics.store(false, Ordering::SeqCst);
        assert!(reader.read().await.memory.is_some());
    }

    #[tokio::test]
    async fn the_graphics_are_read_only_when_asked() {
        let (reader, state) = reader(LONG);
        reader.read().await;
        let reads = || state.graphics_reads.load(Ordering::SeqCst);
        assert_eq!(reads(), 0);
        let (a, b) = tokio::join!(reader.graphics(), reader.graphics());
        assert_eq!(a.as_ref().unwrap().busy, 0.0);
        assert_eq!(a, b);
        // The first time it looks twice.
        assert_eq!(reads(), 2);
        assert_eq!(state.reads.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_temperature_is_read_only_when_asked() {
        let (reader, state) = reader(LONG);
        reader.read().await;
        reader.graphics().await;
        let reads = || state.temperature_reads.load(Ordering::SeqCst);
        assert_eq!(reads(), 0);
        assert_eq!(reader.graphics_temperature().await, Some(54.0));
        assert_eq!(reader.graphics_temperature().await, Some(54.0));
        assert_eq!(reads(), 1);
    }

    #[tokio::test]
    async fn the_graphics_do_not_wait_for_the_rest() {
        let (reader, state) = reader(LONG);
        state.hangs.store(true, Ordering::SeqCst);
        let (rest, graphics) = tokio::join!(reader.read(), reader.graphics());
        state.hangs.store(false, Ordering::SeqCst);
        assert_eq!(rest, Reading::default());
        assert!(graphics.is_some());
    }
}
