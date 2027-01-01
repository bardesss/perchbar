//! How busy this PC is, for widgets with the `load` permission.
//!
//! Only totals: nothing in here knows a program, a website, or the name or
//! address of a network.

#[cfg(test)]
pub mod fake;
mod meter;
mod reader;
mod windows;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// The memory of the PC, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub used: u64,
    pub total: u64,
}

/// What goes over all network connections together, in bytes per second.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Network {
    pub down: f64,
    pub up: f64,
}

/// One reading. What Windows does not tell is `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Reading {
    /// 0 to 1, over all processors.
    pub cpu: Option<f64>,
    pub memory: Option<Memory>,
    /// Also `None` without a connection.
    pub network: Option<Network>,
}

pub type Read = Pin<Box<dyn Future<Output = Reading> + Send>>;

/// The load. The scheduler only knows this trait.
pub trait Load: Send + Sync {
    /// Reads it now. Takes half a second when there is nothing recent to
    /// compare with, and never more than a few seconds: without an answer
    /// from Windows everything is `None`. Nothing is read between calls.
    fn read(&self) -> Read;
}

/// The load of this PC.
pub fn of_windows() -> Arc<dyn Load> {
    Arc::new(reader::Reader::new(windows::Windows, Default::default()))
}

/// No figures at all, for tests that are not about them.
pub struct NoLoad;

impl Load for NoLoad {
    fn read(&self) -> Read {
        Box::pin(async { Reading::default() })
    }
}
