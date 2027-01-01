//! A load for tests.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use super::{Graphics, Load, Read, ReadGraphics, ReadTemperature, Reading};

/// Gives the reading of a test, and counts how often it was asked.
#[derive(Default)]
pub struct FakeLoad {
    pub reading: Mutex<Reading>,
    pub graphics: Mutex<Option<Graphics>>,
    pub graphics_asked: AtomicUsize,
    pub temperature: Mutex<Option<f64>>,
    pub temperature_asked: AtomicUsize,
    pub asked: AtomicUsize,
    /// While set, an answer takes a minute.
    pub slow: AtomicBool,
}

impl Load for FakeLoad {
    fn read(&self) -> Read {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let (reading, slow) = (
            self.reading.lock().unwrap().clone(),
            self.slow.load(Ordering::SeqCst),
        );
        Box::pin(async move {
            if slow {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
            reading
        })
    }

    fn graphics(&self) -> ReadGraphics {
        self.graphics_asked.fetch_add(1, Ordering::SeqCst);
        let graphics = self.graphics.lock().unwrap().clone();
        Box::pin(async move { graphics })
    }

    fn graphics_temperature(&self) -> ReadTemperature {
        self.temperature_asked.fetch_add(1, Ordering::SeqCst);
        let temperature = *self.temperature.lock().unwrap();
        Box::pin(async move { temperature })
    }
}
