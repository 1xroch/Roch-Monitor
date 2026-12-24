//! Graphics cards, through Roch GPU's own vendor backends: NVAPI and NVML for NVIDIA, ADL/ADLX for
//! AMD, IGCL for Intel Arc. The rows are Roch GPU's telemetry table (`telemetry_table.rs`): the same
//! sensors, the same names and units, and the same rule that a sensor the card never reports gets
//! no row rather than a column of dashes.
//!
//! Read-only. Only the backend's initialise, capability and telemetry reads are called; none of its
//! setters are reachable from here.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use roch_core::{GpuBackend, GpuCapabilities, GpuDevice, GpuError, GpuTelemetry, VoltageControlStyle};

use crate::engine::{Batch, Source};
use crate::model::{DeviceInfo, DeviceKind, Group, SensorInfo};

/// Concrete vendor dispatch (no `dyn GpuBackend` vtable), so fat LTO dead-strips every overclocking,
/// V/F curve, fan-curve and reset setter from the vendored GPU backends in Roch Monitor.
enum GpuDriver {
    #[cfg(windows)]
    Nvidia(Box<roch_nvidia::NvidiaBackend>),
    #[cfg(windows)]
    Amd(Box<roch_amd::AmdBackend>),
    #[cfg(windows)]
    Intel(Box<roch_intel::IntelBackend>),
    #[cfg(target_os = "linux")]
    Amdgpu(Box<roch_amdgpu::AmdgpuBackend>),
}

impl GpuDriver {
    fn initialize(&mut self) -> Result<(), GpuError> {
        match self {
            #[cfg(windows)]
            Self::Nvidia(b) => b.initialize(),
            #[cfg(windows)]
            Self::Amd(b) => b.initialize(),
            #[cfg(windows)]
            Self::Intel(b) => b.initialize(),
            #[cfg(target_os = "linux")]
            Self::Amdgpu(b) => b.initialize(),
        }
    }

    fn backend_name(&self) -> String {
        match self {
            #[cfg(windows)]
            Self::Nvidia(b) => GpuBackend::backend_name(b.as_ref()),
            #[cfg(windows)]
            Self::Amd(b) => GpuBackend::backend_name(b.as_ref()),
            #[cfg(windows)]
            Self::Intel(b) => GpuBackend::backend_name(b.as_ref()),
            #[cfg(target_os = "linux")]
            Self::Amdgpu(b) => GpuBackend::backend_name(b.as_ref()),
        }
    }

    fn devices(&self) -> &[GpuDevice] {
        match self {
            #[cfg(windows)]
            Self::Nvidia(b) => b.devices(),
            #[cfg(windows)]
            Self::Amd(b) => b.devices(),
            #[cfg(windows)]
            Self::Intel(b) => b.devices(),
            #[cfg(target_os = "linux")]
            Self::Amdgpu(b) => b.devices(),
        }
    }

    fn read_telemetry(&mut self, gpu: usize) -> Result<GpuTelemetry, GpuError> {
        match self {
            #[cfg(windows)]
            Self::Nvidia(b) => b.read_telemetry(gpu),
            #[cfg(windows)]
            Self::Amd(b) => b.read_telemetry(gpu),
            #[cfg(windows)]
            Self::Intel(b) => b.read_telemetry(gpu),
            #[cfg(target_os = "linux")]
            Self::Amdgpu(b) => b.read_telemetry(gpu),
        }
    }

    fn measure_extra_clocks(&mut self, gpu: usize) -> BTreeMap<String, f64> {
        match self {
            #[cfg(windows)]
            Self::Nvidia(b) => b.measure_extra_clocks(gpu),
            #[cfg(windows)]
            Self::Amd(b) => b.measure_extra_clocks(gpu),
            #[cfg(windows)]
            Self::Intel(b) => b.measure_extra_clocks(gpu),
            #[cfg(target_os = "linux")]
            Self::Amdgpu(b) => b.measure_extra_clocks(gpu),
        }
    }
}

type Maker = fn() -> GpuDriver;

#[cfg(windows)]
const VENDORS: [(&str, Maker); 3] = [
    ("NVIDIA", || GpuDriver::Nvidia(Box::new(roch_nvidia::NvidiaBackend::new()))),
    ("AMD", || GpuDriver::Amd(Box::new(roch_amd::AmdBackend::new()))),
    ("Intel", || GpuDriver::Intel(Box::new(roch_intel::IntelBackend::new()))),
];

#[cfg(target_os = "linux")]
const VENDORS: [(&str, Maker); 1] = [("AMD", || GpuDriver::Amdgpu(Box::new(roch_amdgpu::AmdgpuBackend::new())))];

#[cfg(not(any(windows, target_os = "linux")))]
const VENDORS: [(&str, Maker); 0] = [];

struct Card {
    backend: usize,
    index: usize,
    device: DeviceInfo,
    caps: GpuCapabilities,
    nvidia: bool,
    /// The numbered clock domains seen running (at least [`DOMAIN_RUNNING_MHZ`]) at least once. One
    /// that never has gets no row: the walk on a 5070 Ti carries type 31, which reads a flat 5 kHz.
    ticking: std::collections::BTreeSet<i32>,
}

pub struct Gpus {
    backends: Vec<GpuDriver>,
    cards: Vec<Card>,
    status: String,
}

impl Gpus {
    pub fn detect(out: &mut Batch) -> Option<Gpus> {
        let mut backends: Vec<GpuDriver> = Vec::new();
        let mut cards = Vec::new();
        let mut tried = Vec::new();
        for (vendor, make) in VENDORS {
            // A vendor library that panics must not stop the next one being tried.
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let mut b = make();
                let r = b.initialize();
                (b, r)
            }));
            match outcome {
                Ok((backend, Ok(()))) if !backend.devices().is_empty() => {
                    let slot = backends.len();
                    let devices = backend.devices().to_vec();
                    // Monitoring only inspects `power_limit_is_offset` (AMD) and `voltage_style`
                    // (Intel Arc). Deriving those directly avoids calling `capabilities()` on
                    // every GPU at startup (which queries V/F curves, OCP and voltage rails).
                    let caps = match vendor {
                        "AMD" => GpuCapabilities { power_limit_is_offset: true, ..GpuCapabilities::default() },
                        "Intel" => GpuCapabilities {
                            voltage_style: VoltageControlStyle::Percent,
                            ..GpuCapabilities::default()
                        },
                        _ => GpuCapabilities::default(),
                    };
                    for d in devices {
                        let caps = caps.clone();
                        let number = cards.len();
                        let mut detail = Vec::new();
                        if !d.driver_version.is_empty() && d.driver_version != "unknown" {
                            detail.push(format!("driver {}", d.driver_version));
                        }
                        if d.vram_megabytes > 0 {
                            detail.push(format!("{} GB", (d.vram_megabytes as f64 / 1024.0).round()));
                        }
                        if !d.bus_id.is_empty() {
                            detail.push(d.bus_id.clone());
                        }
                        let detail_text = if detail.is_empty() {
                            backend.backend_name().to_owned()
                        } else {
                            format!("{} · {}", backend.backend_name(), detail.join(" · "))
                        };
                        cards.push(Card {
                            backend: slot,
                            index: d.index,
                            device: DeviceInfo::new(format!("gpu{number}"), DeviceKind::Gpu, d.name.clone())
                                .detail(detail_text)
                                .order(number as u32),
                            caps,
                            nvidia: vendor == "NVIDIA",
                            ticking: Default::default(),
                        });
                    }
                    backends.push(backend);
                }
                Ok((backend, Ok(()))) => tried.push(format!("{}: no GPUs", backend.backend_name())),
                Ok((backend, Err(e))) => tried.push(format!("{}: {}", backend.backend_name(), e.message)),
                Err(_) => tried.push(format!("{vendor}: the backend panicked")),
            }
        }
        if cards.is_empty() {
            out.status(format!("Graphics: no supported GPU. Tried {}.", tried.join("; ")));
            return None;
        }
        // Two of the same card read "2× AMD Radeon RX 7900 XT", as in the window's summary.
        let mut names: Vec<(&str, usize)> = Vec::new();
        for card in &cards {
            match names.iter_mut().find(|(name, _)| *name == card.device.name) {
                Some((_, count)) => *count += 1,
                None => names.push((&card.device.name, 1)),
            }
        }
        let names: Vec<String> =
            names.iter().map(|&(name, n)| if n > 1 { format!("{n}× {name}") } else { name.to_owned() }).collect();
        let status = format!("Graphics: {} via Roch GPU's backends.", names.join(", "));
        Some(Gpus { backends, cards, status })
    }
}

/// Below this a numbered clock domain is not running: every real one on a 5070 Ti is 100 MHz or more,
/// and type 31 reads 0.005.
const DOMAIN_RUNNING_MHZ: f64 = 1.0;

fn mhz(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { f64::NAN }
}

/// The core clock. amdgpu reads 0 while an idle card has its graphics core gated off, and that is what
/// the core is doing; the Windows backends' 0 is a clock that did not read.
fn core_mhz(v: f64) -> f64 {
    if cfg!(target_os = "linux") && v == 0.0 { v } else { mhz(v) }
}

fn positive(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { f64::NAN }
}

/// Decimals Roch GPU gives a supplemental sensor by its unit.
fn decimals_for(unit: &str) -> u8 {
    match unit {
        "°C" | "W" | "%" | "GT/s" | "MB/s" => 1,
        "V" => 3,
        "A" => 2,
        _ => 0,
    }
}

/// Parse an NVAPI/NVML performance state string like `"P0"`, `"P2"`, `"P8"` into its numeric level.
fn parse_pstate(text: &str) -> Option<f64> {
    let digits = text.trim().strip_prefix('P').or_else(|| text.trim().strip_prefix('p'))?;
    let n: u32 = digits.parse().ok()?;
    (n <= 16).then_some(n as f64)
}

fn put_card(out: &mut Batch, card: &mut Card, t: &GpuTelemetry, extra: &std::collections::BTreeMap<String, f64>) {
    let dev = card.device.id.as_str();
    let s = |key: &str, group: Group, label: &str, unit: &str, decimals: u8| {
        SensorInfo::new(dev, key, group, label, unit, decimals)
    };

    out.put(
        &s("temp", Group::Temperatures, "GPU Temperature", "°C", 1),
        if t.temperature_c.is_finite() && t.temperature_c > 0.0 { t.temperature_c } else { f64::NAN },
    );
    // NaN is "not exposed"; the model's default of 0.0 is "never set". Neither is a reading.
    if t.hot_spot_c.is_finite() && t.hot_spot_c > 0.0 {
        out.put(&s("hotspot", Group::Temperatures, "GPU Hot Spot", "°C", 1), t.hot_spot_c);
    }
    if t.memory_temperature_c.is_finite() && t.memory_temperature_c > 0.0 {
        out.put(&s("memtemp", Group::Temperatures, "GPU Memory Junction", "°C", 1), t.memory_temperature_c);
    }

    if t.voltage_mv.is_finite() && t.voltage_mv > 0.0 {
        #[cfg(target_os = "linux")]
        let voltage = s("volt", Group::Voltages, "GPU Core Voltage", "mV", 0).source("amdgpu hwmon · vddgfx");
        #[cfg(not(target_os = "linux"))]
        let voltage = s("volt", Group::Voltages, "GPU Core (VID)", "mV", 0);
        out.put(&voltage, t.voltage_mv);
    }
    if t.nvvdd_mv.is_finite() {
        out.put(&s("nvvdd", Group::Voltages, "NVVDD (measured)", "mV", 1), t.nvvdd_mv);
    }
    if t.msvdd_mv.is_finite() {
        out.put(&s("msvdd", Group::Voltages, "MSVDD (measured)", "mV", 1), t.msvdd_mv);
    }

    out.put(&s("clk/core", Group::Clocks, "GPU Core", "MHz", 0), core_mhz(t.core_clock_mhz));
    if let Some(v) = extra.get("coremeasured")
        && !card.caps.power_limit_is_offset
        && card.caps.voltage_style != VoltageControlStyle::Percent
    {
        out.put(&s("clk/coremeasured", Group::Clocks, "GPU Core (measured)", "MHz", 0), *v);
    }
    if t.memory_speed_mbps.is_finite() {
        out.put(&s("clk/memspeed", Group::Clocks, "GPU Memory", "Mbps", 0), t.memory_speed_mbps);
    } else {
        out.put(&s("clk/mem", Group::Clocks, "GPU Memory", "MHz", 0), mhz(t.memory_clock_mhz));
    }
    if t.fabric_clock_mhz.is_finite() {
        out.put(&s("clk/fclk", Group::Clocks, "Fabric (FCLK)", "MHz", 0), t.fabric_clock_mhz);
    }
    if t.soc_clock_mhz.is_finite() {
        out.put(&s("clk/soc", Group::Clocks, "SoC", "MHz", 0), t.soc_clock_mhz);
    }
    for (key, label) in [("xbar", "Crossbar"), ("sys", "SYS"), ("video", "Video")] {
        if let Some(v) = extra.get(key) {
            out.put(&s(&format!("clk/{key}"), Group::Clocks, label, "MHz", 0), *v);
        }
    }
    // The domains NVIDIA only numbers, in ascending type, named where the name has been checked.
    let mut domains: Vec<(i32, f64)> = extra
        .iter()
        .filter_map(|(k, v)| k.strip_prefix("domain").and_then(|n| n.parse().ok()).map(|n| (n, *v)))
        .collect();
    domains.sort_by_key(|d| d.0);
    for (n, v) in domains {
        if v.is_finite() && v >= DOMAIN_RUNNING_MHZ {
            card.ticking.insert(n);
        }
        if !card.ticking.contains(&n) {
            continue;
        }
        #[cfg(windows)]
        let label = roch_nvidia::domain_name(n);
        #[cfg(not(windows))]
        let label = format!("Domain type {n}");
        out.put(&s(&format!("clk/domain{n}"), Group::Clocks, &label, "MHz", 0), v);
    }

    out.put(&s("load/core", Group::Load, "GPU Core Load", "%", 0), t.gpu_load_percent);
    out.put(&s("load/mem", Group::Load, "Memory Controller Load", "%", 0), t.memory_load_percent);

    out.put(&s("power/board", Group::Power, "GPU Board Power", "W", 1), positive(t.power_watts));
    if !card.caps.power_limit_is_offset || t.power_percent.is_finite() {
        out.put(&s("power/tdp", Group::Power, "Total, % of TDP", "%", 1), t.power_percent);
    }

    let rail_count = t.rail_amps.len().max(t.rail_volts.len());
    for i in 0..rail_count {
        #[cfg(windows)]
        let label = roch_nvidia::power_rail_name(i as i32, rail_count as i32);
        #[cfg(not(windows))]
        let label = format!("Rail {i}");
        let amps = t.rail_amps.get(i).copied();
        let volts = t.rail_volts.get(i).copied();
        if let Some(a) = amps {
            out.put(&s(&format!("rail{i}"), Group::Current, &label, "A", 2), a);
        }
        if let Some(v) = volts.filter(|v| v.is_finite() && *v > 0.0) {
            out.put(&s(&format!("rail_v/{i}"), Group::Voltages, &format!("{label} Voltage"), "V", 3), v);
            if let Some(a) = amps.filter(|a| a.is_finite() && *a >= 0.0) {
                out.put(&s(&format!("rail_w/{i}"), Group::Power, &format!("{label} Power"), "W", 1), a * v);
            }
        }
    }

    let fans = t.fan_rpms.len().max(t.fan_percents.len());
    if fans == 0 {
        out.put(&s("fan0", Group::Fans, "GPU Fan", "RPM", 0), t.fan_rpm);
        out.put(&s("duty0", Group::FanDuty, "GPU Fan", "%", 0), t.fan_percent);
    } else {
        for i in 0..fans {
            let label = if fans == 1 { "GPU Fan".to_owned() } else { format!("GPU Fan {}", i + 1) };
            if let Some(rpm) = t.fan_rpms.get(i) {
                out.put(&s(&format!("fan{i}"), Group::Fans, &label, "RPM", 0), *rpm);
            }
            if let Some(pct) = t.fan_percents.get(i) {
                out.put(&s(&format!("duty{i}"), Group::FanDuty, &label, "%", 0), *pct);
            }
        }
    }

    let used_label = if card.caps.power_limit_is_offset { "Dedicated VRAM Used" } else { "VRAM Allocated" };
    out.put(&s("vram/used", Group::Memory, used_label, "MB", 0), t.memory_used_mb);

    if let Some(p) = parse_pstate(&t.perf_state) {
        out.put(&s("pstate", Group::Other, "Performance State", "pstate", 0), p);
    }

    let hottest_chip = t
        .supplemental_sensors
        .iter()
        .filter(|x| x.key.starts_with("nv:memchip-") && x.value.is_finite())
        .map(|x| x.value)
        .reduce(f64::max);
    let mut memchips_parent_emitted = false;
    for x in &t.supplemental_sensors {
        let is_memchip = x.key.starts_with("nv:memchip-");
        if is_memchip && !memchips_parent_emitted {
            memchips_parent_emitted = true;
            if let Some(hottest) = hottest_chip {
                out.put(&s("memchips", Group::Temperatures, "Memory Chips (hottest)", "°C", 1), hottest);
            }
        }
        let key = format!("x/{}", x.key.replace([':', ' '], "-"));
        let group = match x.key.as_str() {
            "amdgpu:vram_usage" | "amdgpu:gtt_usage" | "intel-memory-usage" | "nv:memory-utilization" => Group::Memory,
            _ => Group::for_unit(&x.unit),
        };
        let mut info = s(&key, group, &x.name, &x.unit, decimals_for(&x.unit));
        if is_memchip && hottest_chip.is_some() {
            info = info.parent("memchips");
        }
        out.put(&info, x.value);
    }
    let _ = card.nvidia;
}

impl Source for Gpus {
    fn name(&self) -> &str {
        "Graphics"
    }

    fn poll(&mut self, out: &mut Batch) {
        out.status(self.status.clone());
        for card in &mut self.cards {
            out.device(card.device.clone());
            let backend = &mut self.backends[card.backend];
            match backend.read_telemetry(card.index) {
                Ok(t) => {
                    let extra = if card.nvidia { backend.measure_extra_clocks(card.index) } else { Default::default() };
                    put_card(out, card, &t, &extra);
                }
                Err(e) => out.status(format!("{} ({}: {})", self.status, card.device.name, e.message)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_reports_only_what_it_has() {
        let mut card = Card {
            backend: 0,
            index: 0,
            device: DeviceInfo::new("gpu0", DeviceKind::Gpu, "Test"),
            caps: GpuCapabilities::default(),
            nvidia: false,
            ticking: Default::default(),
        };
        let t = GpuTelemetry {
            temperature_c: 40.0,
            core_clock_mhz: 1500.0,
            memory_clock_mhz: 7000.0,
            power_watts: 0.0,
            fan_rpms: vec![1000.0, 1100.0],
            fan_percents: vec![30.0, 31.0],
            ..GpuTelemetry::default()
        };
        let mut b = Batch::default();
        put_card(&mut b, &mut card, &t, &Default::default());
        let keys: Vec<&str> = b.sensors.iter().map(|s| s.key.as_str()).collect();
        assert!(keys.contains(&"gpu0/temp"));
        assert!(!keys.contains(&"gpu0/hotspot"), "a hot spot never set is not a reading: no row");
        assert!(!keys.contains(&"gpu0/volt"));
        assert!(keys.contains(&"gpu0/fan1"));
        let board = b.values.iter().find(|(k, _)| k == "gpu0/power/board").unwrap().1;
        assert!(board.is_nan(), "0 W is the backend's 'unavailable'");
    }

    #[test]
    fn an_idle_core_reads_zero_where_the_driver_says_so() {
        assert_eq!(core_mhz(1500.0), 1500.0);
        assert!(core_mhz(f64::NAN).is_nan());
        assert_eq!(core_mhz(0.0) == 0.0, cfg!(target_os = "linux"));
    }

    #[test]
    fn a_clock_domain_that_has_only_read_zero_gets_no_row() {
        let mut card = Card {
            backend: 0,
            index: 0,
            device: DeviceInfo::new("gpu0", DeviceKind::Gpu, "Test"),
            caps: GpuCapabilities::default(),
            nvidia: true,
            ticking: Default::default(),
        };
        let t = GpuTelemetry::default();
        let poll = |card: &mut Card, d3: f64, d31: f64| {
            let extra = [("domain3".to_owned(), d3), ("domain31".to_owned(), d31)].into_iter().collect();
            let mut b = Batch::default();
            put_card(&mut b, card, &t, &extra);
            b.values
        };

        for d31 in [0.0, 0.005] {
            let first = poll(&mut card, 540.0, d31);
            assert!(first.iter().any(|(k, v)| k == "gpu0/clk/domain3" && *v == 540.0));
            assert!(!first.iter().any(|(k, _)| k == "gpu0/clk/domain31"), "{d31} MHz is not a running clock");
        }

        // Once it has run, it keeps its row, and a later zero is a reading.
        poll(&mut card, 540.0, 120.0);
        let later = poll(&mut card, 540.0, 0.0);
        assert!(later.iter().any(|(k, v)| k == "gpu0/clk/domain31" && *v == 0.0));
    }

    #[test]
    fn rail_voltages_powers_and_pstate_are_emitted_when_present() {
        let mut card = Card {
            backend: 0,
            index: 0,
            device: DeviceInfo::new("gpu0", DeviceKind::Gpu, "Test"),
            caps: GpuCapabilities::default(),
            nvidia: true,
            ticking: Default::default(),
        };
        let t = GpuTelemetry {
            rail_amps: vec![16.0, 150.0],
            rail_volts: vec![12.0, 0.985],
            perf_state: "P2".into(),
            ..GpuTelemetry::default()
        };
        let mut b = Batch::default();
        put_card(&mut b, &mut card, &t, &Default::default());
        let val = |k: &str| b.values.iter().find(|(key, _)| key == k).map(|(_, v)| *v);
        assert_eq!(val("gpu0/rail0"), Some(16.0));
        assert_eq!(val("gpu0/rail_v/0"), Some(12.0));
        assert_eq!(val("gpu0/rail_w/0"), Some(192.0));
        assert_eq!(val("gpu0/rail1"), Some(150.0));
        assert_eq!(val("gpu0/rail_v/1"), Some(0.985));
        assert!((val("gpu0/rail_w/1").unwrap() - 147.75).abs() < 1e-9);
        assert_eq!(val("gpu0/pstate"), Some(2.0));
        assert_eq!(parse_pstate("P0"), Some(0.0));
        assert_eq!(parse_pstate("P8"), Some(8.0));
        assert_eq!(parse_pstate(""), None);
    }

    #[test]
    fn memory_chips_fold_under_hottest_parent_and_vram_usage_groups_under_memory() {
        let mut card = Card {
            backend: 0,
            index: 0,
            device: DeviceInfo::new("gpu0", DeviceKind::Gpu, "Test"),
            caps: GpuCapabilities::default(),
            nvidia: true,
            ticking: Default::default(),
        };
        let t = GpuTelemetry {
            supplemental_sensors: vec![
                roch_core::SupplementalSensor::new("nv:memory-utilization", "VRAM usage", "%", 19.5),
                roch_core::SupplementalSensor::new("intel-memory-usage", "Intel VRAM usage", "%", 11.0),
                roch_core::SupplementalSensor::new("nv:memchip-a0", "Memory chip A0", "°C", 50.0),
                roch_core::SupplementalSensor::new("nv:memchip-b2", "Memory chip B2", "°C", 54.0),
            ],
            ..GpuTelemetry::default()
        };
        let mut b = Batch::default();
        put_card(&mut b, &mut card, &t, &Default::default());
        let info = |k: &str| b.sensors.iter().find(|s| s.key == k).unwrap();
        let val = |k: &str| b.values.iter().find(|(key, _)| key == k).map(|(_, v)| *v);
        assert_eq!(info("gpu0/x/nv-memory-utilization").group, Group::Memory);
        assert_eq!(info("gpu0/x/intel-memory-usage").group, Group::Memory);
        assert_eq!(val("gpu0/memchips"), Some(54.0));
        assert_eq!(info("gpu0/x/nv-memchip-a0").parent.as_deref(), Some("gpu0/memchips"));
        assert_eq!(info("gpu0/x/nv-memchip-b2").parent.as_deref(), Some("gpu0/memchips"));
    }
}
