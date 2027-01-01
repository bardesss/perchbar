//! Devices for tests.

use std::sync::Mutex;

use super::{Battery, Device, Kind};

/// Gives the list of a test, and keeps what it was asked.
#[derive(Default)]
pub struct FakeBattery {
    pub list: Mutex<Vec<Device>>,
    pub listened: Mutex<Vec<bool>>,
}

impl Battery for FakeBattery {
    fn listen(&self, on: bool) {
        self.listened.lock().unwrap().push(on);
    }

    fn devices(&self) -> Vec<Device> {
        self.list.lock().unwrap().clone()
    }
}

pub fn device(name: &str, kind: Kind, level: u8) -> Device {
    Device {
        name: name.into(),
        kind,
        level,
    }
}
