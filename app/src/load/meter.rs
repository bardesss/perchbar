//! Turns the counters of Windows into figures: each one is the difference
//! with the reading before.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::{Memory, Network, Reading};

/// Time the processors spent, all of them together, in any unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTimes {
    pub idle: u64,
    /// Includes `idle`.
    pub total: u64,
}

/// Bytes that went through a network adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Traffic {
    pub received: u64,
    pub sent: u64,
}

/// What is asked of Windows. Tests have their own.
pub trait System: Send + Sync {
    fn cpu(&self) -> Result<CpuTimes, String>;
    fn memory(&self) -> Result<Memory, String>;
    /// The physical network adapters that are connected. A VPN or a virtual
    /// adapter goes through one of these, so it would count twice.
    fn adapters(&self) -> Result<Vec<u64>, String>;
    /// `None` when the adapter is gone or no longer connected.
    fn traffic(&self, adapter: u64) -> Option<Traffic>;
}

#[derive(Debug, Clone, Copy)]
pub struct Times {
    /// Counters older than this are not compared with: the PC may have slept
    /// in between, which the counters of Windows only partly leave out.
    pub old: Duration,
    /// How long to wait for a second look when there is nothing to compare.
    pub first: Duration,
    /// How often to look for other adapters, which costs more than the rest
    /// of a reading together.
    pub adapters: Duration,
}

impl Default for Times {
    fn default() -> Times {
        Times {
            old: Duration::from_secs(15),
            first: Duration::from_millis(500),
            adapters: Duration::from_secs(10),
        }
    }
}

/// The counters of one moment.
struct Counters {
    at: Instant,
    cpu: Option<CpuTimes>,
    /// By adapter. `None` when Windows gave no list.
    traffic: Option<BTreeMap<u64, Traffic>>,
}

/// Remembers the counters of the last reading.
#[derive(Default)]
pub struct Meter {
    last: Option<Counters>,
    /// The adapters to look at, and when they were listed.
    adapters: Option<(Instant, Vec<u64>)>,
    /// The last reading had an error, so the next one needs no log line.
    failed: bool,
}

impl Meter {
    /// Blocks for `times.first` when there is nothing recent to compare with.
    pub fn read(&mut self, system: &dyn System, times: Times) -> Reading {
        let recent = self.last.take().filter(|l| l.at.elapsed() < times.old);
        let mut errors = Vec::new();
        let before = recent.unwrap_or_else(|| {
            let first = self.look(system, times, &mut errors);
            std::thread::sleep(times.first);
            first
        });
        let now = self.look(system, times, &mut errors);
        let memory = keep(system.memory(), &mut errors);
        if let (Some(e), false) = (errors.first(), self.failed) {
            log::warn!("cannot read all of the load: {e}");
        }
        self.failed = !errors.is_empty();
        let reading = Reading {
            cpu: before.cpu.zip(now.cpu).and_then(|(b, n)| busy(b, n)),
            memory,
            network: speed(&before, &now),
        };
        self.last = Some(now);
        reading
    }

    fn look(&mut self, system: &dyn System, times: Times, errors: &mut Vec<String>) -> Counters {
        let cpu = keep(system.cpu(), errors);
        let traffic = self.traffic(system, times, errors);
        Counters {
            at: Instant::now(),
            cpu,
            traffic,
        }
    }

    fn traffic(
        &mut self,
        system: &dyn System,
        times: Times,
        errors: &mut Vec<String>,
    ) -> Option<BTreeMap<u64, Traffic>> {
        let of = |ids: &[u64]| {
            let each = ids.iter().map(|&id| Some((id, system.traffic(id)?)));
            each.collect::<Option<BTreeMap<_, _>>>()
        };
        let listed = self.adapters.take();
        // Without an adapter there may be one any moment, and listing again
        // is the only way to see it.
        let listed = listed.filter(|(at, ids)| at.elapsed() < times.adapters && !ids.is_empty());
        if let Some((at, ids)) = listed {
            // None when one of them is gone.
            if let Some(traffic) = of(&ids) {
                self.adapters = Some((at, ids));
                return Some(traffic);
            }
        }
        let ids = keep(system.adapters(), errors)?;
        // One can go right after the list.
        let traffic = ids.iter().filter_map(|&id| Some((id, system.traffic(id)?)));
        let traffic = traffic.collect();
        self.adapters = Some((Instant::now(), ids));
        Some(traffic)
    }
}

fn keep<T>(result: Result<T, String>, errors: &mut Vec<String>) -> Option<T> {
    result.map_err(|e| errors.push(e)).ok()
}

/// The part of the time between two readings that the processors worked.
fn busy(before: CpuTimes, now: CpuTimes) -> Option<f64> {
    let total = now.total.checked_sub(before.total).filter(|&t| t > 0)?;
    let idle = now.idle.checked_sub(before.idle)?;
    Some((1.0 - idle as f64 / total as f64).clamp(0.0, 1.0))
}

/// `None` without a connection. An adapter that was not there before, and a
/// counter that started over, count as 0.
fn speed(before: &Counters, now: &Counters) -> Option<Network> {
    let traffic = now.traffic.as_ref().filter(|t| !t.is_empty())?;
    let old = before.traffic.as_ref();
    let secs = now.at.duration_since(before.at).as_secs_f64();
    let (mut down, mut up) = (0, 0);
    for (id, now) in traffic {
        if let Some(before) = old.and_then(|t| t.get(id)) {
            down += now.received.saturating_sub(before.received);
            up += now.sent.saturating_sub(before.sent);
        }
    }
    let rate = |bytes: u64| if secs > 0.0 { bytes as f64 / secs } else { 0.0 };
    Some(Network {
        down: rate(down),
        up: rate(up),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const MB: u64 = 1_000_000;

    /// A PC whose counters move by `step` each time they are read.
    #[derive(Default)]
    struct Pc {
        cpu: Option<CpuTimes>,
        cpu_step: (u64, u64),
        memory: Option<Memory>,
        adapters: BTreeMap<u64, Traffic>,
        step: u64,
        list_fails: bool,
        lists: usize,
        looks: usize,
    }

    struct Fake(Mutex<Pc>);

    impl Fake {
        fn edit<R>(&self, f: impl FnOnce(&mut Pc) -> R) -> R {
            f(&mut self.0.lock().unwrap())
        }
    }

    impl System for Fake {
        fn cpu(&self) -> Result<CpuTimes, String> {
            self.edit(|pc| {
                pc.looks += 1;
                let now = pc.cpu.as_mut().ok_or("no processor")?;
                now.idle += pc.cpu_step.0;
                now.total += pc.cpu_step.1;
                Ok(*now)
            })
        }
        fn memory(&self) -> Result<Memory, String> {
            self.edit(|pc| pc.memory.ok_or("no memory".into()))
        }
        fn adapters(&self) -> Result<Vec<u64>, String> {
            self.edit(|pc| {
                pc.lists += 1;
                match pc.list_fails {
                    true => Err("no list".into()),
                    false => Ok(pc.adapters.keys().copied().collect()),
                }
            })
        }
        fn traffic(&self, adapter: u64) -> Option<Traffic> {
            self.edit(|pc| {
                let step = pc.step;
                let now = pc.adapters.get_mut(&adapter)?;
                now.received += step;
                now.sent += step / 2;
                Some(*now)
            })
        }
    }

    fn traffic(bytes: u64) -> Traffic {
        Traffic {
            received: bytes,
            sent: bytes,
        }
    }

    /// 25% busy, 4 of 16 bytes of memory in use, one adapter.
    fn pc() -> Fake {
        Fake(Mutex::new(Pc {
            cpu: Some(CpuTimes {
                idle: 1000,
                total: 9000,
            }),
            cpu_step: (75, 100),
            memory: Some(Memory { used: 4, total: 16 }),
            adapters: BTreeMap::from([(1, traffic(50 * MB))]),
            step: MB,
            ..Pc::default()
        }))
    }

    const QUICK: Times = Times {
        old: Duration::from_secs(60),
        first: Duration::from_millis(20),
        adapters: Duration::from_secs(60),
    };

    /// `bytes` in the time of one wait, give or take a slow computer.
    fn is_rate(rate: f64, bytes: u64) -> bool {
        let most = bytes as f64 / QUICK.first.as_secs_f64();
        rate > 0.0 && rate <= most
    }

    #[test]
    fn the_first_reading_looks_twice() {
        let pc = pc();
        let r = Meter::default().read(&pc, QUICK);
        assert_eq!(r.cpu, Some(0.25), "not the average since Windows started");
        assert_eq!(r.memory, Some(Memory { used: 4, total: 16 }));
        let net = r.network.unwrap();
        assert!(is_rate(net.down, MB), "{net:?}");
        assert_eq!(net.up, net.down / 2.0);
        assert_eq!(pc.edit(|pc| pc.looks), 2);
    }

    #[test]
    fn the_next_reading_compares_with_the_last() {
        let (pc, mut meter) = (pc(), Meter::default());
        meter.read(&pc, QUICK);
        pc.edit(|pc| pc.cpu_step = (10, 100));
        std::thread::sleep(QUICK.first);
        let r = meter.read(&pc, QUICK);
        assert_eq!(r.cpu, Some(0.9));
        assert!(is_rate(r.network.unwrap().down, MB));
        assert_eq!(pc.edit(|pc| pc.looks), 3);
    }

    #[test]
    fn after_sleep_it_starts_again() {
        let (pc, mut meter) = (pc(), Meter::default());
        let times = Times {
            old: Duration::from_millis(40),
            ..QUICK
        };
        meter.read(&pc, times);
        std::thread::sleep(Duration::from_millis(60));
        // What the counters did while nobody looked.
        pc.edit(|pc| {
            pc.cpu.as_mut().unwrap().total += 1_000_000;
            pc.adapters.get_mut(&1).unwrap().received += 1_000_000 * MB;
        });
        let r = meter.read(&pc, times);
        assert_eq!(r.cpu, Some(0.25));
        assert!(is_rate(r.network.unwrap().down, MB));
        assert_eq!(pc.edit(|pc| pc.looks), 4);
    }

    #[test]
    fn a_new_adapter_counts_from_its_first_reading() {
        let (pc, mut meter) = (pc(), Meter::default());
        let times = Times {
            adapters: Duration::ZERO,
            ..QUICK
        };
        meter.read(&pc, times);
        pc.edit(|pc| pc.adapters.insert(2, traffic(900_000 * MB)));
        std::thread::sleep(QUICK.first);
        let down = |r: Reading| r.network.unwrap().down;
        assert!(is_rate(down(meter.read(&pc, times)), MB));
        std::thread::sleep(QUICK.first);
        assert!(is_rate(down(meter.read(&pc, times)), 2 * MB));
    }

    #[test]
    fn an_adapter_that_goes_brings_a_new_list() {
        let (pc, mut meter) = (pc(), Meter::default());
        meter.read(&pc, QUICK);
        assert_eq!(pc.edit(|pc| pc.lists), 1);
        pc.edit(|pc| pc.adapters = BTreeMap::from([(2, traffic(7 * MB))]));
        std::thread::sleep(QUICK.first);
        let r = meter.read(&pc, QUICK);
        assert_eq!(pc.edit(|pc| pc.lists), 2);
        let none = Network { down: 0.0, up: 0.0 };
        assert_eq!(r.network, Some(none), "nothing to compare with yet");
        std::thread::sleep(QUICK.first);
        assert!(is_rate(meter.read(&pc, QUICK).network.unwrap().down, MB));
    }

    #[test]
    fn a_counter_that_starts_over_is_not_a_speed() {
        let (pc, mut meter) = (pc(), Meter::default());
        meter.read(&pc, QUICK);
        pc.edit(|pc| {
            pc.adapters.insert(1, traffic(0));
            pc.cpu = Some(CpuTimes { idle: 0, total: 0 });
        });
        std::thread::sleep(QUICK.first);
        let r = meter.read(&pc, QUICK);
        assert_eq!(r.network, Some(Network { down: 0.0, up: 0.0 }));
        assert_eq!(r.cpu, None);
    }

    #[test]
    fn without_a_network_the_rest_still_works() {
        let (pc, mut meter) = (pc(), Meter::default());
        pc.edit(|pc| pc.adapters.clear());
        let r = meter.read(&pc, QUICK);
        assert_eq!(r.network, None);
        assert_eq!(r.cpu, Some(0.25));
        // A cable goes in: the next list has it.
        pc.edit(|pc| pc.adapters.insert(1, traffic(0)));
        std::thread::sleep(QUICK.first);
        assert!(meter.read(&pc, QUICK).network.is_some());
    }

    #[test]
    fn a_call_that_fails_costs_only_its_own_figure() {
        let pc = pc();
        pc.edit(|pc| pc.cpu = None);
        let r = Meter::default().read(&pc, QUICK);
        assert_eq!(r.cpu, None);
        assert!(r.memory.is_some() && r.network.is_some());

        let pc = self::pc();
        pc.edit(|pc| (pc.memory, pc.list_fails) = (None, true));
        let r = Meter::default().read(&pc, QUICK);
        assert_eq!((r.memory, r.network), (None, None));
        assert_eq!(r.cpu, Some(0.25));
    }
}
