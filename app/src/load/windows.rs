//! The counters of Windows. None of these needs extra rights.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, FILETIME};
use windows::Win32::Graphics::DXCore::{
    DXCoreAdapterState, DXCoreCreateAdapterFactory, IDXCoreAdapter, IDXCoreAdapterFactory,
    IDXCoreAdapterList, DXCORE_ADAPTER_ATTRIBUTE_D3D11_GRAPHICS,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG, DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfEntry2, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, NET_LUID_LH};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Ioctl::{DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE};
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetRawCounterArrayW,
    PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_HCOUNTER, PDH_HQUERY,
    PDH_MORE_DATA, PDH_NO_DATA, PDH_RAW_COUNTER_ITEM_W,
};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::System::IO::DeviceIoControl;

use super::meter::{Part, Parts, System, Traffic, Worked};
use super::Memory;

/// Windows numbers the disks from 0, with a gap where one was taken out.
const DISKS: u32 = 16;

/// How long to wait after an error of the graphics counters, and how often to
/// look whether a chip without a name got one. Both cost more than a reading.
const AGAIN: Duration = Duration::from_secs(60);

/// `AdapterTemperatureCelsius`, which the Windows crate has no name for.
const TEMPERATURE: DXCoreAdapterState = DXCoreAdapterState(6);

#[derive(Default)]
pub struct Windows {
    graphics: Mutex<Counters>,
    chips: Mutex<Option<Chips>>,
}

/// The graphics counters, opened when a widget first asks: that takes a third
/// of a second.
#[derive(Default)]
struct Counters {
    engines: Option<Engines>,
    /// The last error, and when it was.
    failed: Option<(Instant, String)>,
}

/// `HardwareInterface`, the first bit of `InterfaceAndOperStatusFlags`.
const HARDWARE: u8 = 1;

impl System for Windows {
    fn cpu(&self) -> Result<Worked, String> {
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        // SAFETY: three places of our own to write to.
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }
            .map_err(|e| format!("processor: {e}"))?;
        Ok(Worked {
            idle: ticks(idle),
            // The time in the kernel has the idle time in it.
            total: ticks(kernel) + ticks(user),
        })
    }

    fn memory(&self) -> Result<Memory, String> {
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `status` is our own and says how large it is.
        unsafe { GlobalMemoryStatusEx(&mut status) }.map_err(|e| format!("memory: {e}"))?;
        Ok(Memory {
            used: status.ullTotalPhys.saturating_sub(status.ullAvailPhys),
            total: status.ullTotalPhys,
        })
    }

    fn adapters(&self) -> Result<Vec<u64>, String> {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        // SAFETY: on success Windows points `table` at a table of its own,
        // which is read only here and freed once. Its rows follow each other
        // from `Table` on, `NumEntries` of them.
        unsafe {
            let result = GetIfTable2(&mut table);
            if result != ERROR_SUCCESS || table.is_null() {
                return Err(format!("network adapters: error {}", result.0));
            }
            let first = (&raw const (*table).Table).cast::<MIB_IF_ROW2>();
            let rows = std::slice::from_raw_parts(first, (*table).NumEntries as usize);
            let used = rows.iter().filter(|r| counts(r));
            let ids = used.map(|r| r.InterfaceLuid.Value).collect();
            FreeMibTable(table.cast());
            Ok(ids)
        }
    }

    fn traffic(&self, adapter: u64) -> Option<Traffic> {
        let mut row = MIB_IF_ROW2 {
            InterfaceLuid: NET_LUID_LH { Value: adapter },
            ..Default::default()
        };
        // SAFETY: `row` is our own and names the adapter.
        let result = unsafe { GetIfEntry2(&mut row) };
        (result == ERROR_SUCCESS && counts(&row)).then_some(Traffic {
            received: row.InOctets,
            sent: row.OutOctets,
        })
    }

    fn disks(&self) -> Result<BTreeMap<u32, Worked>, String> {
        // Not every kind of disk counts, so one without an answer is no error.
        Ok((0..DISKS).filter_map(|n| Some((n, disk(n)?))).collect())
    }

    fn graphics(&self) -> Result<Parts, String> {
        let mut counters = self.graphics.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, error)) = &counters.failed {
            if at.elapsed() < AGAIN {
                return Err(error.clone());
            }
        }
        let engines = counters.engines.take();
        let read = engines.map_or_else(Engines::open, Ok).and_then(|mut e| {
            let parts = e.read()?;
            Ok((e, parts))
        });
        counters.failed = None;
        match read {
            Ok((engines, parts)) => {
                counters.engines = Some(engines);
                Ok(parts)
            }
            Err(error) => {
                counters.failed = Some((Instant::now(), error.clone()));
                Err(error)
            }
        }
    }

    fn graphics_temperature(&self) -> Result<Option<f64>, String> {
        let error = |e: windows::core::Error| format!("graphics temperature: {e}");
        let mut chips = self.chips.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: a plain question to an object of our own.
        let listed = chips.take().filter(|c| !unsafe { c.0.IsStale() });
        let listed = match listed {
            Some(c) => c,
            None => Chips::list().map_err(error)?,
        };
        let warmest = warmest(listed.temperatures());
        *chips = Some(listed);
        Ok(warmest)
    }
}

fn disk(number: u32) -> Option<Worked> {
    let name = HSTRING::from(format!(r"\\.\PhysicalDrive{number}"));
    let mut counters = DISK_PERFORMANCE::default();
    let size = size_of::<DISK_PERFORMANCE>() as u32;
    // SAFETY: a handle without any access, so it cannot read or write the
    // disk, closed here; `counters` is our own and as large as it says.
    unsafe {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let plain = FILE_FLAGS_AND_ATTRIBUTES(0);
        let disk = CreateFileW(&name, 0, share, None, OPEN_EXISTING, plain, None).ok()?;
        let to = Some((&raw mut counters).cast());
        let mut got = 0;
        let asked = DeviceIoControl(
            disk,
            IOCTL_DISK_PERFORMANCE,
            None,
            0,
            to,
            size,
            Some(&mut got),
            None,
        );
        let _ = CloseHandle(disk);
        asked.ok()?;
    }
    Some(Worked {
        idle: counters.IdleTime.try_into().ok()?,
        total: counters.QueryTime.try_into().ok()?,
    })
}

/// The counters behind the graphics figure of Task Manager.
struct Engines {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    /// The graphics chips, as in the names of the counters. An AI processor
    /// has the same counters and is not in here.
    cards: BTreeSet<String>,
    /// All that had counters when `cards` was made.
    known: BTreeSet<String>,
    /// When `cards` was made.
    listed: Instant,
}

// SAFETY: the handles may be used from any thread, one at a time.
unsafe impl Send for Engines {}

impl Engines {
    fn open() -> Result<Engines, String> {
        let mut engines = Engines {
            query: PDH_HQUERY::default(),
            counter: PDH_HCOUNTER::default(),
            cards: BTreeSet::new(),
            known: BTreeSet::new(),
            listed: Instant::now(),
        };
        // SAFETY: two places of our own to write to. Dropping `engines`
        // closes the query, and the counter with it.
        unsafe {
            check(PdhOpenQueryW(None, 0, &mut engines.query))?;
            let path = w!(r"\GPU Engine(*)\Utilization Percentage");
            check(PdhAddEnglishCounterW(
                engines.query,
                path,
                0,
                &mut engines.counter,
            ))?;
        }
        Ok(engines)
    }

    fn read(&mut self) -> Result<Parts, String> {
        let (at, all) = self.counters()?;
        let card = |part: &Part| card_of(&part.name).map(str::to_owned);
        let found: BTreeSet<String> = all.keys().filter_map(card).collect();
        if must_list(&found, &self.known, &self.cards, self.listed.elapsed()) {
            self.cards = cards()?;
            self.known = found;
            self.listed = Instant::now();
        }
        let real = |part: &Part| card_of(&part.name).is_some_and(|c| self.cards.contains(c));
        let worked = all.into_iter().filter(|(part, _)| real(part)).collect();
        Ok(Parts { at, worked })
    }

    /// For each program apart, and the moment they are of.
    fn counters(&self) -> Result<(Instant, BTreeMap<Part, u64>), String> {
        // SAFETY: the query and the counter are open.
        let collected = unsafe { PdhCollectQueryData(self.query) };
        let at = Instant::now();
        if collected == PDH_NO_DATA {
            return Ok((at, BTreeMap::new()));
        }
        check(collected)?;
        let (mut size, mut count) = (0, 0);
        // SAFETY: Windows only says how much room it needs.
        let asked = unsafe { PdhGetRawCounterArrayW(self.counter, &mut size, &mut count, None) };
        if asked != PDH_MORE_DATA {
            check(asked)?;
            return Ok((at, BTreeMap::new()));
        }
        // Of u64, so the items in it are aligned.
        let mut room = vec![0u64; (size as usize).div_ceil(8)];
        let items = room.as_mut_ptr().cast::<PDH_RAW_COUNTER_ITEM_W>();
        // SAFETY: `room` has the size that Windows asked for. It starts with
        // `count` items, whose names are in the rest of it.
        unsafe {
            let got = Some(items);
            check(PdhGetRawCounterArrayW(
                self.counter,
                &mut size,
                &mut count,
                got,
            ))?;
            let items = std::slice::from_raw_parts(items, count as usize);
            let valid = [PDH_CSTATUS_VALID_DATA, PDH_CSTATUS_NEW_DATA];
            let items = items.iter().filter(|i| valid.contains(&i.RawValue.CStatus));
            let each = items.filter_map(|i| {
                let part = part(&i.szName.to_string().ok()?)?;
                Some((part, i.RawValue.FirstValue.try_into().ok()?))
            });
            Ok((at, each.collect()))
        }
    }
}

impl Drop for Engines {
    fn drop(&mut self) {
        // SAFETY: closed once; nothing uses it after this.
        unsafe { PdhCloseQuery(self.query) };
    }
}

fn check(status: u32) -> Result<(), String> {
    match status {
        0 => Ok(()),
        e => Err(format!("graphics: error {e:#x}")),
    }
}

/// Whether to list the graphics chips again: for one with counters that is new,
/// and now and then for one that is not in the list. Mostly that is an AI
/// processor, but a chip can also have its counters before its name.
fn must_list(
    found: &BTreeSet<String>,
    known: &BTreeSet<String>,
    cards: &BTreeSet<String>,
    age: Duration,
) -> bool {
    !found.is_subset(known) || (age >= AGAIN && !found.is_subset(cards))
}

/// The graphics chips as DXCore lists them, for their temperature.
struct Chips(IDXCoreAdapterList);

// SAFETY: the objects of DXCore may be used from any thread.
unsafe impl Send for Chips {}

impl Chips {
    fn list() -> windows::core::Result<Chips> {
        // SAFETY: plain calls on objects that are released when they go.
        unsafe {
            let factory: IDXCoreAdapterFactory = DXCoreCreateAdapterFactory()?;
            let graphics = [DXCORE_ADAPTER_ATTRIBUTE_D3D11_GRAPHICS];
            Ok(Chips(factory.CreateAdapterList(&graphics)?))
        }
    }

    /// Of the chips that tell it.
    fn temperatures(&self) -> Vec<f32> {
        // SAFETY: a plain question to an object of our own.
        let count = unsafe { self.0.GetAdapterCount() };
        let each = (0..count).filter_map(|n| {
            // The first of the chips that work as this one.
            let (index, mut celsius) = (0u32, 0f32);
            // SAFETY: Windows reads `index` and writes `celsius`, both our own
            // and as large as it is told.
            unsafe {
                let chip: IDXCoreAdapter = self.0.GetAdapter(n).ok()?;
                if !chip.IsQueryStateSupported(TEMPERATURE) {
                    return None;
                }
                let asked = chip.QueryState(
                    TEMPERATURE,
                    size_of::<u32>(),
                    Some((&raw const index).cast()),
                    size_of::<f32>(),
                    (&raw mut celsius).cast(),
                );
                asked.ok()?;
            }
            Some(celsius)
        });
        each.collect()
    }
}

/// A chip that says 0 does not measure it.
fn warmest(celsius: Vec<f32>) -> Option<f64> {
    let real = celsius.into_iter().filter(|c| c.is_finite() && *c > 0.0);
    real.reduce(f32::max).map(f64::from)
}

/// Splits `pid_8_luid_0x00000000_0x00012DC1_phys_0_eng_0_engtype_3D`.
fn part(counter: &str) -> Option<Part> {
    let at = counter.find("_luid_")?;
    Some(Part {
        name: counter[at + 1..].into(),
        user: counter[..at].into(),
    })
}

/// The `0x00000000_0x00012DC1` in the name of a part.
fn card_of(part: &str) -> Option<&str> {
    let (card, _) = part.strip_prefix("luid_")?.split_once("_phys_")?;
    Some(card)
}

/// The graphics chips of this PC, without the one that Windows imitates.
fn cards() -> Result<BTreeSet<String>, String> {
    let error = |e: windows::core::Error| format!("graphics: {e}");
    let mut cards = BTreeSet::new();
    // SAFETY: plain calls on objects that are released when they go.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(error)?;
        for n in 0.. {
            let Ok(card) = factory.EnumAdapters1(n) else {
                break;
            };
            let card = card.GetDesc1().map_err(error)?;
            if !DXGI_ADAPTER_FLAG(card.Flags as i32).contains(DXGI_ADAPTER_FLAG_SOFTWARE) {
                let id = card.AdapterLuid;
                cards.insert(format!("0x{:08X}_0x{:08X}", id.HighPart, id.LowPart));
            }
        }
    }
    Ok(cards)
}

fn ticks(time: FILETIME) -> u64 {
    u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
}

/// Whether it is a real adapter with a connection, not a virtual one or a
/// filter on top of one.
fn counts(row: &MIB_IF_ROW2) -> bool {
    row.InterfaceAndOperStatusFlags._bitfield & HARDWARE != 0 && row.OperStatus == IfOperStatusUp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_pc_has_a_processor_and_memory() {
        let before = Windows::default().cpu().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let after = Windows::default().cpu().unwrap();
        assert!(after.total > before.total);
        assert!(after.idle >= before.idle);
        assert!(after.total - before.total >= after.idle - before.idle);

        let memory = Windows::default().memory().unwrap();
        assert!(0 < memory.used && memory.used < memory.total);
    }

    // A test computer may have no physical adapter, so there is no more to
    // expect than that the two calls agree.
    #[test]
    fn the_adapters_in_the_list_have_counters() {
        let adapters = Windows::default().adapters().unwrap();
        let traffic = adapters
            .iter()
            .filter_map(|&a| Windows::default().traffic(a));
        assert_eq!(traffic.count(), adapters.len());
        assert_eq!(
            Windows::default().traffic(u64::MAX),
            None,
            "no such adapter"
        );
    }

    #[test]
    fn the_disks_have_counters() {
        let windows = Windows::default();
        let before = windows.disks().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let after = windows.disks().unwrap();
        assert!(!before.is_empty(), "Windows is on a disk");
        for (n, b) in before {
            assert!(after[&n].total > b.total, "disk {n}");
            assert!(after[&n].idle >= b.idle, "disk {n}");
        }
    }

    #[test]
    fn the_name_of_a_counter_has_the_card_the_part_and_the_user() {
        let name = "luid_0x00000000_0x00012DC1_phys_0_eng_0_engtype_3D";
        let part = part(&format!("pid_8_{name}")).unwrap();
        assert_eq!((&*part.name, &*part.user), (name, "pid_8"));
        assert_eq!(card_of(&part.name), Some("0x00000000_0x00012DC1"));
        assert_eq!(super::part("something else"), None);
        assert_eq!(card_of("luid_1"), None);
    }

    #[test]
    fn a_chip_without_a_name_is_looked_up_again_later() {
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
        let (gpu, both): (BTreeSet<String>, BTreeSet<String>) =
            (set(&["gpu"]), set(&["gpu", "ai"]));
        let soon = Duration::from_secs(1);
        assert!(
            must_list(&gpu, &set(&[]), &set(&[]), soon),
            "the first time"
        );
        assert!(must_list(&both, &gpu, &gpu, soon), "a new one");
        assert!(!must_list(&both, &both, &gpu, soon));
        assert!(must_list(&both, &both, &gpu, AGAIN));
        // All have a name, or one went away.
        assert!(!must_list(&gpu, &both, &both, AGAIN));
    }

    #[test]
    fn the_warmest_chip_that_measures_counts() {
        assert_eq!(warmest(vec![41.5, 54.0, 0.0]), Some(54.0));
        assert_eq!(warmest(vec![0.0, f32::NAN, -1.0]), None);
        assert_eq!(warmest(vec![]), None);
    }

    // Not every graphics chip tells it.
    #[test]
    fn the_temperature_is_one_of_a_chip_or_not_there() {
        let windows = Windows::default();
        for _ in 0..2 {
            let celsius = windows.graphics_temperature().unwrap();
            assert!(celsius.is_none_or(|c| c > 0.0 && c < 130.0), "{celsius:?}");
        }
    }

    // A test computer may have no graphics chip: then there are no counters,
    // and that is no error either.
    #[test]
    fn the_graphics_cards_have_counters_or_there_are_none() {
        let windows = Windows::default();
        let first = windows.graphics().unwrap();
        let next = windows.graphics().unwrap();
        for (part, time) in &first.worked {
            assert!(part.name.contains("eng_"), "{part:?}");
            assert!(part.user.starts_with("pid_"), "{part:?}");
            assert!(next.worked.get(part).is_none_or(|n| n >= time), "{part:?}");
        }
    }
}
