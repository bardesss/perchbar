//! Turns the counters of Windows into figures: each one is the difference
//! with the reading before.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use super::{Graphics, Memory, Network, Past, Reading};

/// Time that the processors together, or a disk, spent. In any unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Worked {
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
    fn cpu(&self) -> Result<Worked, String>;
    fn memory(&self) -> Result<Memory, String>;
    /// The physical network adapters that are connected. A VPN or a virtual
    /// adapter goes through one of these, so it would count twice.
    fn adapters(&self) -> Result<Vec<u64>, String>;
    /// `None` when the adapter is gone or no longer connected.
    fn traffic(&self, adapter: u64) -> Option<Traffic>;
    /// Each disk, by number.
    fn disks(&self) -> Result<BTreeMap<u32, Worked>, String>;
    /// Empty without graphics.
    fn graphics(&self) -> Result<Parts, String>;
    /// In degrees Celsius, of the warmest chip. `None` when no chip tells.
    fn graphics_temperature(&self) -> Result<Option<f64>, String>;
}

/// A part of a graphics chip, such as the one for video, and who uses it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Part {
    /// The chip and the part.
    pub name: String,
    /// Only to tell programs apart.
    pub user: String,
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
    /// The past has at most one reading in this time, so two widgets that
    /// ask in turn do not fill it twice as fast.
    pub apart: Duration,
    /// How far the past goes back.
    pub past: Duration,
}

impl Default for Times {
    fn default() -> Times {
        Times {
            old: Duration::from_secs(15),
            first: Duration::from_millis(500),
            adapters: Duration::from_secs(10),
            apart: Duration::from_millis(1500),
            past: Duration::from_secs(62),
        }
    }
}

/// How many readings a past has: about a minute of a widget that runs every
/// 2 seconds.
const PAST: usize = 30;

/// The last readings of one figure.
#[derive(Default)]
struct History {
    /// With the moment its place was taken.
    values: VecDeque<(Instant, f64)>,
}

impl History {
    /// Adds the reading of now. One that is not known leaves a gap, which a
    /// line cannot show, so the past starts again after it.
    fn push(&mut self, value: Option<f64>, times: Times) -> Vec<f64> {
        let Some(value) = value else {
            *self = History::default();
            return Vec::new();
        };
        let last = self.values.back().map(|(at, _)| *at);
        let at = match last.filter(|at| at.elapsed() < times.apart) {
            Some(at) => {
                self.values.pop_back();
                at
            }
            None => Instant::now(),
        };
        self.values.retain(|(at, _)| at.elapsed() < times.past);
        self.values.push_back((at, value));
        if self.values.len() > PAST {
            self.values.pop_front();
        }
        self.values.iter().map(|(_, value)| *value).collect()
    }
}

/// The counters of one moment.
struct Counters {
    at: Instant,
    cpu: Option<Worked>,
    /// By adapter. `None` when Windows gave no list.
    traffic: Option<BTreeMap<u64, Traffic>>,
    /// By disk.
    disks: BTreeMap<u32, Worked>,
}

/// Remembers the counters of the last reading.
#[derive(Default)]
pub struct Meter {
    last: Option<Counters>,
    /// The adapters to look at, and when they were listed.
    adapters: Option<(Instant, Vec<u64>)>,
    /// The last reading had an error, so the next one needs no log line.
    failed: bool,
    cpu: History,
    memory: History,
    disk: History,
}

impl Meter {
    /// Blocks for `times.first` when there is nothing recent to compare with.
    pub fn read(&mut self, system: &dyn System, times: Times) -> Reading {
        let recent = self.last.take().filter(|l| l.at.elapsed() < times.old);
        let mut errors = Vec::new();
        if recent.is_none() {
            (self.cpu, self.memory, self.disk) = Default::default();
        }
        let before = recent.unwrap_or_else(|| {
            let first = self.look(system, times, &mut errors);
            std::thread::sleep(times.first);
            first
        });
        let now = self.look(system, times, &mut errors);
        let memory = keep(system.memory(), &mut errors);
        report(&mut self.failed, &errors);
        let cpu = before.cpu.zip(now.cpu).and_then(|(b, n)| busy(b, n));
        let disk = busiest(&before.disks, &now.disks);
        let in_use = memory.map(|m| m.used as f64 / m.total.max(1) as f64);
        let reading = Reading {
            cpu,
            memory,
            network: speed(&before, &now),
            disk,
            past: Past {
                cpu: self.cpu.push(cpu, times),
                memory: self.memory.push(in_use, times),
                disk: self.disk.push(disk, times),
            },
        };
        self.last = Some(now);
        reading
    }

    fn look(&mut self, system: &dyn System, times: Times, errors: &mut Vec<String>) -> Counters {
        let cpu = keep(system.cpu(), errors);
        let disks = keep(system.disks(), errors).unwrap_or_default();
        let traffic = self.traffic(system, times, errors);
        Counters {
            at: Instant::now(),
            cpu,
            traffic,
            disks,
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

/// How long each part of the graphics chips had worked at one moment.
#[derive(Debug, Clone)]
pub struct Parts {
    /// When it was so: asking Windows can take longer than that.
    pub at: Instant,
    /// In units of 100 ns, for each program apart.
    pub worked: BTreeMap<Part, u64>,
}

/// As [`Meter`], for the graphics.
#[derive(Default)]
pub struct GraphicsMeter {
    last: Option<Parts>,
    failed: bool,
    past: History,
}

impl GraphicsMeter {
    /// Blocks for `times.first` when there is nothing recent to compare with.
    pub fn read(&mut self, system: &dyn System, times: Times) -> Option<Graphics> {
        let recent = self.last.take().filter(|l| l.at.elapsed() < times.old);
        if recent.is_none() {
            self.past = History::default();
        }
        let mut errors = Vec::new();
        let mut look = || keep(system.graphics(), &mut errors).filter(|p| !p.worked.is_empty());
        let before = recent.or_else(|| {
            let first = look()?;
            std::thread::sleep(times.first);
            Some(first)
        });
        let now = before.as_ref().and_then(|_| look());
        report(&mut self.failed, &errors);
        let busy = before.zip(now.as_ref()).map(|(b, n)| busiest_part(&b, n));
        self.last = now;
        let past = self.past.push(busy, times);
        busy.map(|busy| Graphics { busy, past })
    }
}

/// Reads the temperature of the graphics.
#[derive(Default)]
pub struct Thermometer {
    failed: bool,
}

impl Thermometer {
    pub fn read(&mut self, system: &dyn System) -> Option<f64> {
        let mut errors = Vec::new();
        let celsius = keep(system.graphics_temperature(), &mut errors);
        report(&mut self.failed, &errors);
        celsius.flatten()
    }
}

/// The part that worked most. Several programs can use one part, one after
/// the other, so their times add up.
fn busiest_part(before: &Parts, now: &Parts) -> f64 {
    let time = (now.at.duration_since(before.at).as_nanos() / 100).max(1);
    let known: BTreeSet<&str> = before.worked.keys().map(|p| &*p.name).collect();
    let mut parts: BTreeMap<&str, u64> = BTreeMap::new();
    for (part, &worked) in &now.worked {
        let since = match before.worked.get(part) {
            Some(&old) => worked.saturating_sub(old),
            // A program that is new started to count after the last look. With
            // more than that, or with others on a part without a last look,
            // it is not new: it was left out the last time.
            None if u128::from(worked) <= time && known.contains(&*part.name) => worked,
            None => 0,
        };
        *parts.entry(&part.name).or_default() += since;
    }
    let most = parts.into_values().max().unwrap_or(0);
    (most as f64 / time as f64).clamp(0.0, 1.0)
}

/// Writes the first error to the log, and no more until all is well again.
fn report(failed: &mut bool, errors: &[String]) {
    if let (Some(e), false) = (errors.first(), *failed) {
        log::warn!("cannot read all of the load: {e}");
    }
    *failed = !errors.is_empty();
}

fn keep<T>(result: Result<T, String>, errors: &mut Vec<String>) -> Option<T> {
    result.map_err(|e| errors.push(e)).ok()
}

/// How busy the busiest disk was. `None` without disks. One that was not
/// there before counts as 0.
fn busiest(before: &BTreeMap<u32, Worked>, now: &BTreeMap<u32, Worked>) -> Option<f64> {
    let each = now.iter().map(|(n, &disk)| {
        let before = before.get(n);
        before.and_then(|&b| busy(b, disk)).unwrap_or(0.0)
    });
    each.reduce(f64::max)
}

/// The part of the time between two readings that was not idle.
fn busy(before: Worked, now: Worked) -> Option<f64> {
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
        cpu: Option<Worked>,
        cpu_step: (u64, u64),
        memory: Option<Memory>,
        adapters: BTreeMap<u64, Traffic>,
        step: u64,
        list_fails: bool,
        lists: usize,
        disks: BTreeMap<u32, Worked>,
        disk_steps: BTreeMap<u32, (u64, u64)>,
        graphics: BTreeMap<Part, u64>,
        /// How long an answer about the graphics takes after the moment it is of.
        graphics_takes: Duration,
        looks: usize,
    }

    struct Fake(Mutex<Pc>);

    impl Fake {
        fn edit<R>(&self, f: impl FnOnce(&mut Pc) -> R) -> R {
            f(&mut self.0.lock().unwrap())
        }
    }

    impl System for Fake {
        fn cpu(&self) -> Result<Worked, String> {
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
        fn disks(&self) -> Result<BTreeMap<u32, Worked>, String> {
            self.edit(|pc| {
                for (n, disk) in &mut pc.disks {
                    let (idle, total) = pc.disk_steps[n];
                    disk.idle += idle;
                    disk.total += total;
                }
                Ok(pc.disks.clone())
            })
        }
        fn graphics(&self) -> Result<Parts, String> {
            let (at, takes) = (Instant::now(), self.edit(|pc| pc.graphics_takes));
            let worked = self.edit(|pc| pc.graphics.clone());
            std::thread::sleep(takes);
            Ok(Parts { at, worked })
        }
        fn graphics_temperature(&self) -> Result<Option<f64>, String> {
            Ok(None)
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
            cpu: Some(Worked {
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
        apart: Duration::ZERO,
        past: Duration::from_secs(60),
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
            pc.cpu = Some(Worked { idle: 0, total: 0 });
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

    #[test]
    fn the_busiest_disk_counts() {
        let (pc, mut meter) = (pc(), Meter::default());
        assert_eq!(meter.read(&pc, QUICK).disk, None, "no disk answers");
        let new = Worked { idle: 9, total: 10 };
        pc.edit(|pc| {
            pc.disks = BTreeMap::from([(0, new), (2, new)]);
            pc.disk_steps = BTreeMap::from([(0, (75, 100)), (2, (40, 100))]);
        });
        assert_eq!(meter.read(&pc, QUICK).disk, Some(0.0), "first seen now");
        assert_eq!(meter.read(&pc, QUICK).disk, Some(0.6));
        // The busy one is taken out.
        pc.edit(|pc| pc.disks.remove(&2));
        assert_eq!(meter.read(&pc, QUICK).disk, Some(0.25));
    }

    #[test]
    fn the_past_ends_with_now() {
        let (pc, mut meter) = (pc(), Meter::default());
        assert_eq!(meter.read(&pc, QUICK).past.cpu, [0.25]);
        pc.edit(|pc| pc.cpu_step = (10, 100));
        let past = meter.read(&pc, QUICK).past;
        assert_eq!(past.cpu, [0.25, 0.9]);
        assert_eq!(past.memory, [0.25, 0.25]);
        assert!(past.disk.is_empty(), "not known");
        for _ in 0..40 {
            meter.read(&pc, QUICK);
        }
        pc.edit(|pc| pc.cpu_step = (100, 100));
        let cpu = meter.read(&pc, QUICK).past.cpu;
        assert_eq!(cpu.len(), 30);
        assert_eq!(cpu[28..], [0.9, 0.0]);
    }

    #[test]
    fn a_figure_that_was_gone_starts_a_new_past() {
        let (pc, mut meter) = (pc(), Meter::default());
        meter.read(&pc, QUICK);
        let memory = pc.edit(|pc| pc.memory.take());
        let past = meter.read(&pc, QUICK).past;
        assert!(past.memory.is_empty());
        assert_eq!(past.cpu.len(), 2);
        pc.edit(|pc| pc.memory = memory);
        assert_eq!(meter.read(&pc, QUICK).past.memory, [0.25]);
    }

    #[test]
    fn a_pause_starts_a_new_past() {
        let (pc, mut meter) = (pc(), Meter::default());
        let times = Times {
            old: Duration::from_millis(40),
            ..QUICK
        };
        meter.read(&pc, times);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(meter.read(&pc, times).past.cpu, [0.25]);
    }

    #[test]
    fn the_past_goes_back_in_time_and_not_in_readings() {
        let (pc, mut meter) = (pc(), Meter::default());
        let times = Times {
            past: Duration::from_millis(300),
            ..QUICK
        };
        meter.read(&pc, times);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(meter.read(&pc, times).past.cpu.len(), 2);
        std::thread::sleep(Duration::from_millis(200));
        // The first one is too old by now.
        assert!(meter.read(&pc, times).past.cpu.len() < 3);
    }

    #[test]
    fn readings_close_together_take_one_place_in_the_past() {
        let (pc, mut meter) = (pc(), Meter::default());
        let times = Times {
            apart: Duration::from_millis(200),
            ..QUICK
        };
        meter.read(&pc, times);
        pc.edit(|pc| pc.cpu_step = (10, 100));
        assert_eq!(meter.read(&pc, times).past.cpu, [0.9], "the newest");
        std::thread::sleep(Duration::from_millis(220));
        assert_eq!(meter.read(&pc, times).past.cpu, [0.9, 0.9]);
    }

    fn part(name: &str, user: &str) -> Part {
        Part {
            name: name.into(),
            user: user.into(),
        }
    }

    /// Lets the graphics work `ms` for a user between two readings that
    /// are at least 100 ms apart, and says how busy it was.
    fn works(pc: &Fake, meter: &mut GraphicsMeter, ms: &[(&str, &str, u64)]) -> f64 {
        std::thread::sleep(Duration::from_millis(100));
        pc.edit(|pc| {
            for (name, user, ms) in ms {
                *pc.graphics.entry(part(name, user)).or_default() += ms * 10_000;
            }
        });
        meter.read(pc, QUICK).unwrap().busy
    }

    #[test]
    fn the_busiest_part_of_the_graphics_counts() {
        let (pc, mut meter) = (pc(), GraphicsMeter::default());
        assert_eq!(meter.read(&pc, QUICK), None, "no graphics");
        pc.edit(|pc| pc.graphics = BTreeMap::from([(part("3d", "a"), 1 << 40)]));
        assert_eq!(meter.read(&pc, QUICK).unwrap().busy, 0.0);
        // Programs on one part add up, parts do not. A program that is new
        // counts from its start.
        let busy = works(
            &pc,
            &mut meter,
            &[("3d", "a", 20), ("3d", "b", 20), ("video", "a", 30)],
        );
        assert!(busy > 0.05 && busy <= 0.4, "{busy}");
        let busy = works(&pc, &mut meter, &[("video", "a", 1)]);
        assert!(busy > 0.0 && busy <= 0.01, "{busy}");
        // A program that stops takes its counter along.
        pc.edit(|pc| pc.graphics.remove(&part("3d", "a")));
        assert_eq!(works(&pc, &mut meter, &[]), 0.0);
        assert_eq!(works(&pc, &mut meter, &[("3d", "b", 60_000)]), 1.0);
        let past = meter.read(&pc, QUICK).unwrap().past;
        assert_eq!(past.len(), 6);
        assert_eq!(past[4..], [1.0, 0.0]);
    }

    #[test]
    fn with_two_graphics_chips_the_busiest_counts() {
        let (pc, mut meter) = (pc(), GraphicsMeter::default());
        let (small, large) = ("luid_1_phys_0_eng_0", "luid_2_phys_0_eng_0");
        let both = [(part(small, "a"), 5), (part(large, "a"), 5)];
        pc.edit(|pc| pc.graphics = BTreeMap::from(both));
        meter.read(&pc, QUICK);
        // They have the same parts, which do not add up.
        let busy = works(&pc, &mut meter, &[(small, "a", 10), (large, "a", 30)]);
        assert!(busy > 0.03 && busy <= 0.3, "{busy}");
        // The large one sleeps and has no counters.
        pc.edit(|pc| pc.graphics.remove(&part(large, "a")));
        let busy = works(&pc, &mut meter, &[(small, "a", 10)]);
        assert!(busy > 0.01 && busy <= 0.1, "{busy}");
    }

    #[test]
    fn a_program_that_was_left_out_once_is_not_new() {
        let (pc, mut meter) = (pc(), GraphicsMeter::default());
        pc.edit(|pc| pc.graphics = BTreeMap::from([(part("3d", "a"), 0)]));
        meter.read(&pc, QUICK);
        // It worked an hour before this.
        assert_eq!(works(&pc, &mut meter, &[("3d", "b", 3_600_000)]), 0.0);
    }

    #[test]
    fn a_chip_that_is_new_in_the_list_starts_at_nothing() {
        let (pc, mut meter) = (pc(), GraphicsMeter::default());
        pc.edit(|pc| pc.graphics = BTreeMap::from([(part("3d", "a"), 0)]));
        meter.read(&pc, QUICK);
        // Each of them alone could be a program that just started.
        let old = [
            ("new 3d", "a", 40),
            ("new 3d", "b", 40),
            ("new 3d", "c", 40),
        ];
        assert_eq!(works(&pc, &mut meter, &old), 0.0);
        assert!(works(&pc, &mut meter, &[("new 3d", "c", 20)]) > 0.0);
    }

    #[test]
    fn a_slow_answer_about_the_graphics_is_of_the_moment_it_was_asked() {
        let (pc, mut meter) = (pc(), GraphicsMeter::default());
        pc.edit(|pc| {
            pc.graphics = BTreeMap::from([(part("3d", "a"), 0)]);
            pc.graphics_takes = Duration::from_millis(200);
        });
        meter.read(&pc, QUICK);
        pc.edit(|pc| pc.graphics_takes = Duration::ZERO);
        // At least 300 ms after the last look, of which 200 in the answer.
        let busy = works(&pc, &mut meter, &[("3d", "a", 30)]);
        assert!(busy > 0.0 && busy <= 0.1, "{busy}");
    }

    #[test]
    fn after_a_pause_the_graphics_start_again() {
        let (pc, mut meter) = (pc(), GraphicsMeter::default());
        let times = Times {
            old: Duration::from_millis(40),
            ..QUICK
        };
        pc.edit(|pc| pc.graphics = BTreeMap::from([(part("3d", "a"), 0)]));
        meter.read(&pc, times);
        std::thread::sleep(Duration::from_millis(60));
        pc.edit(|pc| pc.graphics.insert(part("3d", "a"), 1 << 40));
        let now = meter.read(&pc, times).unwrap();
        assert_eq!((now.busy, now.past), (0.0, vec![0.0]));
    }
}
