//! What Windows itself keeps about Bluetooth devices.
//!
//! Only properties that are stored already are read: this does not contact a
//! device, and so takes nothing from its battery.

use std::sync::Arc;

use windows::core::{Ref, GUID, HSTRING, PCWSTR};
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DeviceWatcher,
    DeviceWatcherStatus,
};
use windows::Foundation::TypedEventHandler;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW, CM_Get_Device_ID_List_SizeW,
    CM_Locate_DevNodeW, CM_GETIDLIST_FILTER_ENUMERATOR, CM_LOCATE_DEVNODE_NORMAL, CONFIGRET,
    CR_BUFFER_SMALL, CR_INVALID_DATA, CR_NO_SUCH_DEVNODE, CR_NO_SUCH_VALUE, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::DEVPROPTYPE;
use windows::Win32::Foundation::DEVPROPKEY;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows_collections::IIterable;

use super::levels::Entry;
use super::worker::{System, Times, Watch, Worker};

/// Classic Bluetooth and Bluetooth LE.
const BUSES: [&str; 2] = ["BTHENUM", LE];
const LE: &str = "BTHLE";

const fn key(fmtid: u128, pid: u32) -> DEVPROPKEY {
    DEVPROPKEY {
        fmtid: GUID::from_u128(fmtid),
        pid,
    }
}

const NAME: DEVPROPKEY = key(0xa45c254e_df1c_4efd_8020_67d146a850e0, 14);
const CONTAINER: DEVPROPKEY = key(0x8c7ed206_3f8a_4827_b3ab_ae9e1faefc6c, 2);
const CATEGORY: DEVPROPKEY = key(0x78c34fc8_104a_4aca_9ea4_524d52996e57, 90);
/// These two have no name in the Windows SDK. The settings of Windows show
/// the same level.
const CONNECTED: DEVPROPKEY = key(0x83da6326_97a6_4088_9453_a1923f573b29, 15);
const LEVEL: DEVPROPKEY = key(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5, 2);

/// The same properties, as the watcher wants them.
const WATCHED: [&str; 2] = [
    "{83DA6326-97A6-4088-9453-A1923F573B29} 15",
    "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2",
];
const WATCHED_BUSES: &str =
    r#"System.Devices.DeviceInstanceId:~<"BTHENUM\" OR System.Devices.DeviceInstanceId:~<"BTHLE\""#;

/// Listens to Windows. `changed` runs on a thread of its own.
pub fn start(changed: impl Fn() + Send + 'static) -> Arc<Worker> {
    let system = || {
        // For the whole process, like the media thread does. SAFETY: no
        // arguments; the cookie is not used.
        if let Err(e) = unsafe { CoIncrementMTAUsage() } {
            log::warn!("battery thread: cannot start COM: {e}");
        }
        Windows
    };
    Worker::start(Times::default(), system, changed)
}

struct Windows;

impl System for Windows {
    fn entries(&self) -> Result<Vec<Entry>, String> {
        let mut entries = Vec::new();
        for bus in BUSES {
            let ids = device_ids(bus).map_err(|e| format!("error {} of {bus}", e.0))?;
            entries.extend(ids.iter().filter_map(|id| entry(id, bus == LE)));
        }
        Ok(entries)
    }

    fn watch(&self, changed: Box<dyn Fn() + Send + Sync>) -> Result<Box<dyn Watch>, String> {
        let watcher = Watcher::start(changed).map_err(|e| e.to_string())?;
        Ok(Box::new(watcher))
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The ids of the entries on `bus`, each with a 0 at the end. None without
/// Bluetooth. The ids hold addresses, so they stay in this file.
fn device_ids(bus: &str) -> Result<Vec<Vec<u16>>, CONFIGRET> {
    let bus = wide(bus);
    let bus = PCWSTR(bus.as_ptr());
    // A device that is added between the two calls makes the list longer.
    for _ in 0..3 {
        let mut len = 0;
        // SAFETY: `bus` ends with a 0 and lives until after the calls.
        let size =
            unsafe { CM_Get_Device_ID_List_SizeW(&mut len, bus, CM_GETIDLIST_FILTER_ENUMERATOR) };
        if size != CR_SUCCESS {
            return if is_missing(size) {
                Ok(Vec::new())
            } else {
                Err(size)
            };
        }
        let mut list = vec![0u16; len as usize];
        // SAFETY: as above; the length comes from the slice.
        let got = unsafe { CM_Get_Device_ID_ListW(bus, &mut list, CM_GETIDLIST_FILTER_ENUMERATOR) };
        if got == CR_SUCCESS {
            let ids = list.split(|c| *c == 0).filter(|id| !id.is_empty());
            return Ok(ids.map(|id| [id, &[0]].concat()).collect());
        }
        if is_missing(got) {
            return Ok(Vec::new());
        }
        if got != CR_BUFFER_SMALL {
            return Err(got);
        }
    }
    Err(CR_BUFFER_SMALL)
}

/// Without Bluetooth there is no such bus.
fn is_missing(e: CONFIGRET) -> bool {
    e == CR_NO_SUCH_VALUE || e == CR_NO_SUCH_DEVNODE || e == CR_INVALID_DATA
}

/// None for one that has gone in the meantime.
fn entry(id: &[u16], le: bool) -> Option<Entry> {
    let mut node = 0;
    // SAFETY: `id` ends with a 0.
    let found =
        unsafe { CM_Locate_DevNodeW(&mut node, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) };
    if found != CR_SUCCESS {
        return None;
    }
    let is_device = String::from_utf16_lossy(id)
        .to_ascii_uppercase()
        .contains(r"\DEV_");
    let byte = |key| property(node, key).and_then(|v| v.first().copied());
    Some(Entry {
        container: property(node, &CONTAINER)?,
        name: is_device.then(|| text(node, &NAME)).flatten(),
        category: text(node, &CATEGORY),
        le,
        connected: byte(&CONNECTED).is_some_and(|b| b != 0),
        level: byte(&LEVEL),
    })
}

fn property(node: u32, key: &DEVPROPKEY) -> Option<Vec<u8>> {
    let mut kind = DEVPROPTYPE::default();
    let mut value = vec![0u8; 1024];
    let mut len = value.len() as u32;
    // SAFETY: `len` is the size of `value`.
    let got = unsafe {
        CM_Get_DevNode_PropertyW(node, key, &mut kind, Some(value.as_mut_ptr()), &mut len, 0)
    };
    value.truncate(len as usize);
    (got == CR_SUCCESS).then_some(value)
}

/// A text, or the first of a list of texts.
fn text(node: u32, key: &DEVPROPKEY) -> Option<String> {
    let value = property(node, key)?;
    let (chars, _) = value.as_chunks::<2>();
    let chars = chars.iter().map(|c| u16::from_le_bytes(*c));
    let chars: Vec<u16> = chars.take_while(|c| *c != 0).collect();
    Some(String::from_utf16_lossy(&chars))
}

/// Stops when it is dropped.
struct Watcher(DeviceWatcher);

impl Watcher {
    fn start(changed: Box<dyn Fn() + Send + Sync>) -> windows::core::Result<Watcher> {
        let watched: Vec<HSTRING> = WATCHED.iter().map(|k| HSTRING::from(*k)).collect();
        let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
            &HSTRING::from(WATCHED_BUSES),
            &IIterable::from(watched),
            DeviceInformationKind::Device,
        )?;
        // Windows calls these on threads of its own.
        let changed = Arc::new(changed);
        let tell = changed.clone();
        watcher.Added(&TypedEventHandler::new(
            move |_, _: Ref<DeviceInformation>| {
                tell();
                Ok(())
            },
        ))?;
        let tell = changed.clone();
        watcher.Updated(&TypedEventHandler::new(
            move |_, _: Ref<DeviceInformationUpdate>| {
                tell();
                Ok(())
            },
        ))?;
        watcher.Removed(&TypedEventHandler::new(
            move |_, _: Ref<DeviceInformationUpdate>| {
                changed();
                Ok(())
            },
        ))?;
        watcher.Start()?;
        Ok(Watcher(watcher))
    }
}

impl Watch for Watcher {
    fn works(&self) -> bool {
        let status = self.0.Status();
        status.is_ok_and(|s| {
            s == DeviceWatcherStatus::Started || s == DeviceWatcherStatus::EnumerationCompleted
        })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // Fails when it has stopped already.
        let _ = self.0.Stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On any PC, also one without Bluetooth. Says nothing about the devices
    /// of whoever runs it.
    #[test]
    fn windows_answers() {
        assert!(Windows.entries().is_ok());
        assert!(device_ids("NOSUCHBUS").is_ok_and(|ids| ids.is_empty()));
    }

    #[test]
    fn windows_lets_us_listen() {
        // SAFETY: no arguments; the cookie is not used.
        let _ = unsafe { CoIncrementMTAUsage() };
        let watch = Windows.watch(Box::new(|| {})).unwrap();
        assert!(watch.works());
    }
}
