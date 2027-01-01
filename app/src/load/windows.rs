//! The counters of Windows. None of these needs extra rights.

use windows::Win32::Foundation::{ERROR_SUCCESS, FILETIME};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfEntry2, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2,
};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, NET_LUID_LH};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

use super::meter::{CpuTimes, System, Traffic};
use super::Memory;

pub struct Windows;

/// `HardwareInterface`, the first bit of `InterfaceAndOperStatusFlags`.
const HARDWARE: u8 = 1;

impl System for Windows {
    fn cpu(&self) -> Result<CpuTimes, String> {
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        // SAFETY: three places of our own to write to.
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }
            .map_err(|e| format!("processor: {e}"))?;
        Ok(CpuTimes {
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
        let before = Windows.cpu().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let after = Windows.cpu().unwrap();
        assert!(after.total > before.total);
        assert!(after.idle >= before.idle);
        assert!(after.total - before.total >= after.idle - before.idle);

        let memory = Windows.memory().unwrap();
        assert!(0 < memory.used && memory.used < memory.total);
    }

    // A test computer may have no physical adapter, so there is no more to
    // expect than that the two calls agree.
    #[test]
    fn the_adapters_in_the_list_have_counters() {
        let adapters = Windows.adapters().unwrap();
        let traffic = adapters.iter().filter_map(|&a| Windows.traffic(a));
        assert_eq!(traffic.count(), adapters.len());
        assert_eq!(Windows.traffic(u64::MAX), None, "no such adapter");
    }
}
