use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::engine::{Batch, Source};
use crate::model::{DeviceInfo, Group, SensorInfo};
use crate::system::{SystemInfo, cpu_device};

use super::{number, paths, text};

const CPU: &str = "cpu";
const SYS_CPU: &str = "/sys/devices/system/cpu";

#[derive(Clone, Copy)]
struct Ticks {
    total: u64,
    busy: u64,
}

fn cpu_ticks(contents: &str) -> BTreeMap<Option<u32>, Ticks> {
    contents
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let cpu = fields.next()?.strip_prefix("cpu")?;
            let id = if cpu.is_empty() { None } else { Some(cpu.parse().ok()?) };
            // guest and guest_nice are already included in user and nice.
            let counters: Vec<u64> = fields.take(8).map(str::parse).collect::<Result<_, _>>().ok()?;
            if counters.len() < 4 {
                return None;
            }
            let total: u64 = counters.iter().sum();
            let idle = counters[3] + counters.get(4).copied().unwrap_or(0);
            Some((id, Ticks { total, busy: total - idle }))
        })
        .collect()
}

fn utilization(previous: Ticks, sample: Ticks) -> Option<f64> {
    let elapsed = sample.total.checked_sub(previous.total)?;
    let busy = sample.busy.checked_sub(previous.busy)?;
    (elapsed > 0).then(|| (100.0 * busy as f64 / elapsed as f64).min(100.0))
}

pub(super) struct Cpu {
    device: DeviceInfo,
    /// Each logical processor's name, in the order the rows go: both threads of a core together.
    labels: Vec<(u32, String)>,
    previous: BTreeMap<Option<u32>, Ticks>,
}

impl Cpu {
    pub(super) fn new(sys: &SystemInfo) -> Self {
        let labels = sys
            .topology
            .logical
            .iter()
            .filter_map(|cpu| {
                let label = sys.topology.label(cpu.group, cpu.number)?;
                Some((u32::from(cpu.group) * 64 + u32::from(cpu.number), label))
            })
            .collect();
        Self { device: cpu_device(sys), labels, previous: BTreeMap::new() }
    }
}

impl Source for Cpu {
    fn name(&self) -> &str {
        "CPU counters"
    }

    fn poll(&mut self, out: &mut Batch) {
        let Some(contents) = text("/proc/stat") else {
            self.previous.clear();
            out.status("CPU counters: /proc/stat is unavailable.");
            return;
        };
        let current = cpu_ticks(&contents);
        out.device(self.device.clone());
        out.status("CPU usage from /proc/stat and clocks from cpufreq.");
        let load = SensorInfo::new(CPU, "load/total", Group::Load, "Total CPU Usage", "%", 1).source("/proc/stat");
        let clock =
            SensorInfo::new(CPU, "clock/average", Group::Clocks, "Average CPU Clock", "MHz", 0).source("cpufreq");
        out.declare(load.clone());
        let usage = |id: Option<u32>| -> f64 {
            let sample = self.previous.get(&id).zip(current.get(&id));
            sample.and_then(|(&previous, &ticks)| utilization(previous, ticks)).unwrap_or(f64::NAN)
        };
        out.value(load.key.clone(), usage(None));
        // A processor brought online since the start has no name yet: it goes last, by its number.
        let named = self.labels.iter().filter(|(id, _)| current.contains_key(&Some(*id))).cloned();
        let unnamed = current.keys().flatten().filter(|id| !self.labels.iter().any(|(known, _)| known == *id));
        let threads: Vec<(u32, String)> = named.chain(unnamed.map(|&id| (id, format!("CPU {id}")))).collect();
        let mut clocks = Vec::new();
        for (id, label) in threads {
            let value = usage(Some(id));
            let thread_load = SensorInfo::new(CPU, format!("load/cpu{id}"), Group::Load, &label, "%", 1)
                .parent(&load.key)
                .source("/proc/stat");
            out.put(&thread_load, value);
            let frequency = format!("{SYS_CPU}/cpu{id}/cpufreq/scaling_cur_freq");
            if let Some(khz) = number::<u64>(&frequency).filter(|&v| v > 0) {
                let mhz = khz as f64 / 1000.0;
                let sensor = SensorInfo::new(CPU, format!("clock/cpu{id}"), Group::Clocks, label, "MHz", 0)
                    .parent(&clock.key)
                    .source(frequency);
                clocks.push((sensor, mhz));
            }
        }
        if !clocks.is_empty() {
            out.put(&clock, clocks.iter().map(|(_, mhz)| mhz).sum::<f64>() / clocks.len() as f64);
            for (sensor, mhz) in clocks {
                out.put(&sensor, mhz);
            }
        }
        self.previous = current;
    }

    fn warmup_interval(&self) -> Option<Duration> {
        Some(super::WARMUP)
    }
}

/// Package power from the kernel energy counter when the current user can read it.
pub(super) struct Power {
    packages: Vec<Package>,
}

struct Package {
    name: String,
    energy: PathBuf,
    range: u64,
    previous: Option<(Instant, u64)>,
}

impl Power {
    pub(super) fn detect(out: &mut Batch) -> Option<Self> {
        // Multiple RAPL control types can point to the same package. Use the native Intel driver
        // first, then its MMIO counterpart. Ignore subzones, whose energy overlaps with packages.
        let roots = paths("/sys/class/powercap");
        let mut refused = None;
        for prefix in ["intel-rapl:", "intel-rapl-mmio:", "amd-rapl:"] {
            let packages: Vec<_> = roots
                .iter()
                .filter_map(|path| {
                    let index = path.file_name()?.to_str()?.strip_prefix(prefix)?;
                    index.parse::<u32>().ok()?;
                    let name = text(path.join("name"))?;
                    let range = number(path.join("max_energy_range_uj"))?;
                    let energy = path.join("energy_uj");
                    if std::fs::File::open(&energy).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) {
                        refused.get_or_insert_with(|| energy.clone());
                    }
                    let reading = number(&energy)?;
                    Some(Package { name, energy, range, previous: Some((Instant::now(), reading)) })
                })
                .collect();
            if !packages.is_empty() {
                return Some(Self { packages });
            }
        }
        out.status(match refused {
            // Since 2020 the kernel has kept these to root: fine-grained power says something about
            // what other programs are computing.
            Some(energy) => format!(
                "CPU power: the kernel lets only root read {}. `{}` lets you read it too.",
                energy.display(),
                super::setup::command(" --cpu-power")
            ),
            None => "CPU power: no package energy counters under /sys/class/powercap.".to_owned(),
        });
        None
    }
}

impl Source for Power {
    fn name(&self) -> &str {
        "CPU power"
    }

    fn poll(&mut self, out: &mut Batch) {
        /// Upper bound for a single package RAPL reading (matches Windows MCHBAR's band). A
        /// hardware energy counter that resets to 0 on S3 resume would otherwise look like a full
        /// 262 kJ wrap over a 1 s monotonic interval and permanently poison the session maximum.
        const MAX_PACKAGE_WATTS: f64 = 1000.0;
        /// The counter moves about once a millisecond. The first poll can follow detection within
        /// one step, and read 0 W, which then stays as the session's minimum.
        const SHORTEST: Duration = Duration::from_millis(50);
        out.status("CPU package power from the kernel powercap energy counters.");
        let only_package = self.packages.len() == 1;
        for package in &mut self.packages {
            let early = package.previous.is_some_and(|(before, _)| before.elapsed() < SHORTEST);
            let sample =
                if early { package.previous } else { number::<u64>(&package.energy).map(|v| (Instant::now(), v)) };
            let value = sample
                .zip(package.previous)
                .and_then(|((now, current), (before, previous))| {
                    let micros = current
                        .checked_sub(previous)
                        .or_else(|| package.range.checked_sub(previous)?.checked_add(current))?;
                    let seconds = now.duration_since(before).as_secs_f64();
                    let watts = (seconds > 0.0).then_some(micros as f64 / 1e6 / seconds)?;
                    (0.0..=MAX_PACKAGE_WATTS).contains(&watts).then_some(watts)
                })
                .unwrap_or(f64::NAN);
            let sensor = SensorInfo::new(
                CPU,
                format!("power/{}", package.name),
                Group::Power,
                if only_package { "CPU Package Power".to_owned() } else { format!("CPU {} Power", package.name) },
                "W",
                1,
            )
            .source(package.energy.display().to_string());
            out.put(&sensor, value);
            package.previous = sample;
        }
    }

    fn warmup_interval(&self) -> Option<Duration> {
        Some(super::WARMUP)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_poll_too_soon_after_detection_has_no_power_to_tell() {
        let energy = std::env::temp_dir().join(format!("roch-monitor-energy-{}", std::process::id()));
        std::fs::write(&energy, "1000000\n").unwrap();
        let started = Instant::now();
        let package = Package {
            name: "package-0".into(),
            energy: energy.clone(),
            range: u64::MAX,
            previous: Some((started, 1_000_000)),
        };
        let mut power = Power { packages: vec![package] };
        let mut poll = || {
            let mut batch = Batch::default();
            power.poll(&mut batch);
            batch.values[0].1
        };
        assert!(poll().is_nan(), "the counter has not moved yet, which is not 0 W");
        std::thread::sleep(Duration::from_millis(60));
        std::fs::write(&energy, "3000000\n").unwrap();
        // Counted from detection: the early poll did not move the start.
        let watts = poll();
        assert!(watts > 0.0 && watts <= 2.0 / 0.06, "{watts}");
        std::fs::remove_file(energy).unwrap();
    }

    #[test]
    fn cpu_load_handles_guest_time_and_counter_resets() {
        let before = cpu_ticks("cpu 10 0 10 80 0 0 0 0 3 0\ncpu3 2 1 1 6\nintr 200");
        let after = cpu_ticks("cpu 15 0 15 90 0 0 0 0 5 0\ncpu3 0 0 0 0");
        assert_eq!(utilization(before[&None], after[&None]), Some(50.0));
        assert_eq!(utilization(before[&Some(3)], after[&Some(3)]), None);
        assert_eq!(before.len(), 2);
    }
}
