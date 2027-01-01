//! How busy this PC is, for widgets with the `load` permission.
//!
//! Only totals leave this module: no program, no website, and no name or
//! address of a network, a disk or a graphics chip.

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

/// The readings of about the last minute, oldest first, each from 0 to 1. The
/// last one is that of now. Empty for a figure that is not known.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Past {
    pub cpu: Vec<f64>,
    pub memory: Vec<f64>,
    pub disk: Vec<f64>,
}

/// How busy the graphics are.
#[derive(Debug, Clone, PartialEq)]
pub struct Graphics {
    /// 0 to 1: the busiest part of the busiest chip, as in Task Manager.
    pub busy: f64,
    /// As in [`Past`].
    pub past: Vec<f64>,
}

/// One reading. What Windows does not tell is `None`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    /// 0 to 1, over all processors.
    pub cpu: Option<f64>,
    pub memory: Option<Memory>,
    /// Also `None` without a connection.
    pub network: Option<Network>,
    /// 0 to 1: the part of the time that the busiest disk worked.
    pub disk: Option<f64>,
    pub past: Past,
}

pub type Read = Pin<Box<dyn Future<Output = Reading> + Send>>;
pub type ReadGraphics = Pin<Box<dyn Future<Output = Option<Graphics>> + Send>>;
pub type ReadTemperature = Pin<Box<dyn Future<Output = Option<f64>> + Send>>;

/// The load. The scheduler only knows this trait.
pub trait Load: Send + Sync {
    /// Reads it now. Takes half a second when there is nothing recent to
    /// compare with, and never more than a few seconds: without an answer
    /// from Windows everything is `None`. Nothing is read between calls.
    fn read(&self) -> Read;
    /// The same for the graphics. On its own, as it costs more than all
    /// the rest together and most widgets do not show it.
    fn graphics(&self) -> ReadGraphics;
    /// How warm the graphics are, in degrees Celsius: the warmest chip. On its
    /// own too, as a question to the chip itself could keep it awake.
    fn graphics_temperature(&self) -> ReadTemperature;
}

/// The load of this PC.
pub fn of_windows() -> Arc<dyn Load> {
    Arc::new(reader::Reader::new(
        windows::Windows::default(),
        Default::default(),
    ))
}

/// No figures at all, for tests that are not about them.
pub struct NoLoad;

impl Load for NoLoad {
    fn read(&self) -> Read {
        Box::pin(async { Reading::default() })
    }
    fn graphics(&self) -> ReadGraphics {
        Box::pin(async { None })
    }
    fn graphics_temperature(&self) -> ReadTemperature {
        Box::pin(async { None })
    }
}
