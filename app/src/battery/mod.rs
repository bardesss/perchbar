//! The battery levels of connected Bluetooth devices, for widgets with the
//! `battery` permission.
//!
//! The name of a device is private, as it often holds someone's name:
//! nothing in here writes it to the log, and the types that hold it have no
//! `Debug`. An address never leaves this module.

#[cfg(test)]
pub mod fake;
mod levels;
mod windows;
mod worker;

pub use windows::start;

/// What a device is, as far as Windows says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Headset,
    Mouse,
    Keyboard,
    Controller,
    Other,
}

impl Kind {
    /// As widgets and the settings window get it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Headset => "headset",
            Kind::Mouse => "mouse",
            Kind::Keyboard => "keyboard",
            Kind::Controller => "controller",
            Kind::Other => "other",
        }
    }
}

/// A connected device. No `Debug`: it must not end up in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub kind: Kind,
    /// 0 to 100.
    pub level: u8,
}

/// The devices. The scheduler and the sandbox only know this trait.
pub trait Battery: Send + Sync {
    /// Starts or stops listening. Returns at once.
    fn listen(&self, on: bool);
    /// The last list, by name. Never waits. Empty while not listening, after
    /// an error, and when Windows has not answered for a while.
    fn devices(&self) -> Vec<Device>;
}

/// No devices at all, for tests that are not about them.
pub struct NoBattery;

impl Battery for NoBattery {
    fn listen(&self, _on: bool) {}

    fn devices(&self) -> Vec<Device> {
        Vec::new()
    }
}
