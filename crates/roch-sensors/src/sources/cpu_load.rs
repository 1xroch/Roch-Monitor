//! Core clocks and usage from the Windows performance counters (Roch Viewer's `cpu_clocks`).
//!
//! The P-state ratio HWiNFO shows lives in an MSR inpoutx64 cannot read, and the two other routes
//! Roch Viewer measured were useless (CallNtPowerInformation reports the nominal clock for every
//! core) or slow (WMI, 452 ms a query). These are averages over the interval rather than an
//! instantaneous ratio, which is why they read a little under HWiNFO, and the rows are named for
//! what they are. With PawnIO installed the `msr` source reads APERF, and the effective clock rows
//! stand aside; the usage rows stay, since only the counters have them. The Core Clock rows stand
//! aside on Intel, where the MSRs give each core's ratio too, and on AMD only when the SMU's PM
//! table gives each core's clock: the AMD MSRs give no ratio, and without the table (a dual-CCD
//! part, a Ryzen 7000 or 5000) these are the only core clocks there are.
//!
//!   Core Clock (avg)       nominal × "% Processor Performance": what the busy cores ran at.
//!   Core Effective Clock   nominal × "% Processor Utility": the same scale with idle counted,
//!                          the quantity HWiNFO calls the effective clock.
//!   CPU Usage              "% Processor Time", HWiNFO's Total CPU Usage.
//!
//! Each has one child row per logical processor, folded under it.

use std::time::{Duration, Instant};

use crate::engine::{Batch, Source};
use crate::hw::cpuid::Vendor;
use crate::model::{DeviceInfo, Group, SensorInfo};
use crate::sources::amd_smu;
use crate::sources::intel_mchbar::cpu_device;
use crate::system::SystemInfo;
use crate::win::pdh::{Query, instance_order};

const PERFORMANCE: usize = 0;
const UTILITY: usize = 1;
const FREQUENCY: usize = 2;
const TIME: usize = 3;

/// A performance ratio past this is a counter that wrapped, not a clock.
const MAX_PERCENT: f64 = 1000.0;
const CPU: &str = "cpu";

pub struct CpuLoad {
    query: Query,
    /// When `false`, only `% Processor Time` (at counter index 0) was opened because MSRs already
    /// supply all clock rows.
    with_clock_counters: bool,
    device: DeviceInfo,
    sys: SystemInfo,
    /// Whether the per-core MSRs are being read, which give the effective clocks (see [`clock_rows`]).
    msr: bool,
    smu_clocks: amd_smu::CoreClocksSignal,
    /// The SMU PM table's answer to whether it gives each core's clock, once there is one, and
    /// kept from then on so rows do not come and go.
    pm_core_clocks: Option<bool>,
    started: Instant,
}

/// How long the Core Clock rows wait for the SMU's detection before taking its answer as "no". Its
/// runs are bounded (three attempts a transport, a second each, 0.75 s apart, and two transports),
/// so this is for a driver call that never comes back, after which these rows are better than none.
const PM_TABLE_WAIT: Duration = Duration::from_secs(15);

/// The PM table's answer once detection has given one, or "no" once it has been waited on for
/// longer than [`PM_TABLE_WAIT`].
fn pm_answer(detected: Option<bool>, waited: Duration) -> Option<bool> {
    detected.or_else(|| (waited > PM_TABLE_WAIT).then_some(false))
}

/// (the Core Clock rows, the effective clock rows): which of this source's clocks to show, given
/// whether the per-core MSRs are read and, on AMD, whether the PM table gives each core's clock
/// (`None` while that is still being found out, when the rows wait rather than appear and vanish).
pub fn clock_rows(msr: bool, vendor: Vendor, pm_core_clocks: Option<bool>) -> (bool, bool) {
    match (msr, vendor) {
        (false, _) => (true, true),
        (true, Vendor::Amd) => (pm_core_clocks == Some(false), false),
        (true, _) => (false, false),
    }
}

impl CpuLoad {
    pub fn detect(
        sys: &SystemInfo,
        out: &mut Batch,
        msr: bool,
        smu_clocks: amd_smu::CoreClocksSignal,
    ) -> Option<CpuLoad> {
        let with_clock_counters = !(msr && sys.vendor() != Vendor::Amd);
        // "Processor Information" rather than "Processor": the older object does not break out
        // processor groups and reports nothing useful past 64 threads.
        let counters: &[&str] = if with_clock_counters {
            &[
                r"\Processor Information(*)\% Processor Performance",
                r"\Processor Information(*)\% Processor Utility",
                r"\Processor Information(_Total)\Processor Frequency",
                r"\Processor Information(*)\% Processor Time",
            ]
        } else {
            &[r"\Processor Information(*)\% Processor Time"]
        };
        let Some(mut query) = Query::open(counters) else {
            out.status("CPU clocks and usage: the Processor Information performance counters did not open.");
            return None;
        };
        // The first collection is only a baseline for the rate counters.
        query.collect();
        Some(CpuLoad {
            query,
            with_clock_counters,
            device: cpu_device(sys),
            sys: sys.clone(),
            msr,
            smu_clocks,
            pm_core_clocks: None,
            started: Instant::now(),
        })
    }

    fn label(&self, instance: &str, position: usize) -> String {
        let (group, number) = instance_order(instance);
        if group != u32::MAX
            && number != u32::MAX
            && let Some(l) = self.sys.topology.label(group as u16, number as u8)
        {
            return l;
        }
        format!("CPU {position}")
    }
}

/// The per-processor entries of one counter, in processor order, aggregates dropped.
fn per_thread(rows: Vec<(String, f64)>) -> Vec<(String, f64)> {
    let mut v: Vec<(String, f64)> = rows.into_iter().filter(|(n, _)| !n.ends_with("_Total")).collect();
    v.sort_by_key(|(n, _)| instance_order(n));
    v
}

/// What a processor's row is keyed by: the processor itself, not its place in the list. A counter
/// with no valid sample for one processor leaves it out, and keyed by place every later row then
/// took the next processor's name and load for that tick.
fn thread_key(instance: &str, position: usize) -> String {
    match instance_order(instance) {
        (0, number) if number != u32::MAX => number.to_string(),
        (group, number) if group != u32::MAX && number != u32::MAX => format!("{group}-{number}"),
        _ => format!("p{position}"),
    }
}

fn total(rows: &[(String, f64)]) -> Option<f64> {
    rows.iter().find(|(n, _)| n == "_Total").map(|(_, v)| *v)
}

impl Source for CpuLoad {
    fn name(&self) -> &str {
        "CPU counters"
    }

    fn warmup_interval(&self) -> Option<Duration> {
        Some(Duration::from_millis(230))
    }

    fn poll(&mut self, out: &mut Batch) {
        out.device(self.device.clone());
        if !self.query.collect() {
            // The baseline, or a tick too soon after the last: no reading rather than a wrong one.
            return;
        }
        let time = self.query.array(if self.with_clock_counters { TIME } else { 0 });
        let nominal = if self.with_clock_counters {
            self.query.instance(FREQUENCY, "_Total").filter(|&f| f > 0.0 && f < 100_000.0)
        } else {
            None
        };
        if self.pm_core_clocks.is_none() {
            self.pm_core_clocks = pm_answer(self.smu_clocks.get(), self.started.elapsed());
        }
        let (clocks, effective) = clock_rows(self.msr, self.sys.vendor(), self.pm_core_clocks);
        let waiting = self.msr && self.sys.vendor() == Vendor::Amd && self.pm_core_clocks.is_none();
        let count = time.iter().filter(|(n, _)| !n.ends_with("_Total")).count();
        let nominal_text = nominal.map_or("unknown".into(), |f| format!("{f:.0} MHz"));
        out.status(match (clocks, effective) {
            (true, true) => format!("Performance counters: {count} logical processors, nominal {nominal_text}."),
            (true, false) => format!(
                "Performance counters: usage and core clocks of {count} logical processors, nominal {nominal_text}; effective clocks from the MSRs instead."
            ),
            _ if waiting => format!(
                "Performance counters: usage of {count} logical processors; core clocks wait on the SMU PM table, effective clocks from the MSRs."
            ),
            _ => format!("Performance counters: usage of {count} logical processors; clocks from the MSRs instead."),
        });

        let clock = |pct: f64| -> f64 {
            match nominal {
                Some(n) if (0.0..=MAX_PERCENT).contains(&pct) => n * pct / 100.0,
                _ => f64::NAN,
            }
        };
        if clocks {
            let performance = self.query.array(PERFORMANCE);
            let avg = SensorInfo::new(CPU, "clk/avg", Group::Clocks, "Core Clock (avg)", "MHz", 0)
                .source("nominal × \\Processor Information(_Total)\\% Processor Performance");
            out.put(&avg, total(&performance).map_or(f64::NAN, clock));
            let threads = per_thread(performance);
            let max = threads.iter().map(|(_, v)| clock(*v)).filter(|v| v.is_finite()).fold(f64::NAN, f64::max);
            for (i, (name, pct)) in threads.iter().enumerate() {
                let info = SensorInfo::new(
                    CPU,
                    format!("clk/thread{}", thread_key(name, i)),
                    Group::Clocks,
                    format!("{} Clock", self.label(name, i)),
                    "MHz",
                    0,
                )
                .parent(avg.key.clone())
                .source(format!("nominal × \\Processor Information({name})\\% Processor Performance"));
                out.put(&info, clock(*pct));
            }
            out.put(
                &SensorInfo::new(CPU, "clk/max", Group::Clocks, "Core Clock (max)", "MHz", 0)
                    .source("the fastest logical processor over the interval"),
                max,
            );
        }
        if effective {
            let utility = self.query.array(UTILITY);
            let eff = SensorInfo::new(CPU, "clk/effective", Group::Clocks, "Core Effective Clock", "MHz", 0)
                .source("nominal × \\Processor Information(_Total)\\% Processor Utility (idle counted)");
            out.put(&eff, total(&utility).map_or(f64::NAN, clock));
            for (i, (name, pct)) in per_thread(utility).iter().enumerate() {
                let info = SensorInfo::new(
                    CPU,
                    format!("clk/eff{}", thread_key(name, i)),
                    Group::Clocks,
                    format!("{} Effective Clock", self.label(name, i)),
                    "MHz",
                    0,
                )
                .parent(eff.key.clone())
                .source(format!("nominal × \\Processor Information({name})\\% Processor Utility"));
                out.put(&info, clock(*pct));
            }
        }

        let usage = SensorInfo::new(CPU, "load/total", Group::Load, "Total CPU Usage", "%", 1)
            .source("\\Processor Information(_Total)\\% Processor Time");
        out.put(&usage, total(&time).map_or(f64::NAN, |v| v.clamp(0.0, 100.0)));
        let per = per_thread(time);
        let busiest = per.iter().map(|(_, v)| v.clamp(0.0, 100.0)).fold(f64::NAN, f64::max);
        for (i, (name, pct)) in per.iter().enumerate() {
            let info = SensorInfo::new(
                CPU,
                format!("load/thread{}", thread_key(name, i)),
                Group::Load,
                format!("{} Usage", self.label(name, i)),
                "%",
                1,
            )
            .parent(usage.key.clone())
            .source(format!("\\Processor Information({name})\\% Processor Time"));
            out.put(&info, pct.clamp(0.0, 100.0));
        }
        out.put(&SensorInfo::new(CPU, "load/max", Group::Load, "Max Thread Usage", "%", 1), busiest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregates_are_dropped_and_threads_sorted() {
        let rows = vec![
            ("0,10".to_string(), 1.0),
            ("_Total".to_string(), 5.0),
            ("0,2".to_string(), 2.0),
            ("0,_Total".to_string(), 3.0),
        ];
        assert_eq!(total(&rows), Some(5.0));
        let t = per_thread(rows);
        assert_eq!(t.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), vec!["0,2", "0,10"]);
    }

    #[test]
    fn a_processor_missing_for_a_tick_does_not_rename_the_ones_after_it() {
        let keys = |names: &[&str]| -> Vec<String> {
            let rows = names.iter().map(|n| (n.to_string(), 1.0)).collect();
            per_thread(rows).iter().enumerate().map(|(i, (name, _))| thread_key(name, i)).collect()
        };
        assert_eq!(keys(&["0,15", "0,16", "0,17"]), ["15", "16", "17"]);
        assert_eq!(keys(&["0,15", "0,17"]), ["15", "17"]);
        assert_eq!(keys(&["1,3"]), ["1-3"], "a second processor group keeps its own keys");
    }

    #[test]
    fn amd_keeps_its_core_clocks_when_the_pm_table_has_none() {
        // Without PawnIO the counters give every clock.
        assert_eq!(clock_rows(false, Vendor::Amd, None), (true, true));
        assert_eq!(clock_rows(false, Vendor::Intel, None), (true, true));
        // Intel's MSRs give each core's ratio and APERF: both stand aside.
        assert_eq!(clock_rows(true, Vendor::Intel, None), (false, false));
        // AMD's give APERF only. A single-CCD Ryzen 9000's PM table has each core's clock...
        assert_eq!(clock_rows(true, Vendor::Amd, Some(true)), (false, false));
        // ...a dual-CCD part's, a Ryzen 7000's or 5000's does not, and these are all there is.
        assert_eq!(clock_rows(true, Vendor::Amd, Some(false)), (true, false));
        // Not known yet: wait rather than show rows that would then go blank.
        assert_eq!(clock_rows(true, Vendor::Amd, None), (false, false));
    }

    #[test]
    fn a_detection_that_never_answers_is_not_waited_on_for_ever() {
        let soon = Duration::from_secs(2);
        let late = PM_TABLE_WAIT + Duration::from_secs(1);
        assert_eq!(pm_answer(None, soon), None, "still detecting: wait");
        assert_eq!(pm_answer(Some(true), soon), Some(true));
        assert_eq!(pm_answer(Some(true), late), Some(true), "an answer always wins");
        // A hung detection: the Core Clock rows come back.
        assert_eq!(pm_answer(None, late), Some(false));
        assert_eq!(clock_rows(true, Vendor::Amd, pm_answer(None, late)), (true, false));
    }
}
