//! A load for tests.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use super::{Load, Read, Reading};

/// Gives the reading of a test, and counts how often it was asked.
#[derive(Default)]
pub struct FakeLoad {
    pub reading: Mutex<Reading>,
    pub asked: AtomicUsize,
    /// While set, an answer takes a minute.
    pub slow: AtomicBool,
}

impl Load for FakeLoad {
    fn read(&self) -> Read {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let (reading, slow) = (
            *self.reading.lock().unwrap(),
            self.slow.load(Ordering::SeqCst),
        );
        Box::pin(async move {
            if slow {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
            reading
        })
    }
}
