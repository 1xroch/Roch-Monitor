//! Discover the channels exported by Linux hwmon and preserve their kernel labels.

use std::path::{Path, PathBuf};

use crate::engine::{Batch, Source};
use crate::model::{DeviceInfo, DeviceKind, Group, SensorInfo};
use crate::sources::Options;
use crate::system::{SystemInfo, cpu_device};

use super::{board_voltages, io, number, paths, text};

pub(super) struct Hwmon {
    status: String,
    chips: Vec<Chip>,
}

struct Chip {
    device: DeviceInfo,
    runtime_status: Option<PathBuf>,
    readings: Vec<Reading>,
}

struct Reading {
    info: SensorInfo,
    path: PathBuf,
    channel: Channel,
    /// An input of the board's sensor chip. One that has only ever read exactly zero is not wired
    /// to anything, or not converted yet: the chip's battery input takes a second after loading.
    board: bool,
    seen: bool,
}

#[derive(Clone, Copy)]
struct Channel {
    group: Group,
    name: &'static str,
    unit: &'static str,
    scale: f64,
    decimals: u8,
}

fn channel(file: &str) -> Option<(Channel, &str, &str)> {
    let (base, suffix) = file.split_once('_').unwrap_or((file, ""));
    let (kind, index) = base.split_at(base.find(|c: char| c.is_ascii_digit())?);
    if !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (group, name, unit, scale, decimals) = match (kind, suffix) {
        ("temp", "input") => (Group::Temperatures, "Temperature", "°C", 0.001, 1),
        ("in", "input") => (Group::Voltages, "Voltage", "V", 0.001, 3),
        ("curr", "input") => (Group::Current, "Current", "A", 0.001, 2),
        ("power", "input" | "average") => (Group::Power, "Power", "W", 0.000_001, 1),
        ("fan", "input") => (Group::Fans, "Fan", "RPM", 1.0, 0),
        ("pwm", "") => (Group::FanDuty, "Fan duty", "%", 100.0 / 255.0, 1),
        ("freq", "input") => (Group::Clocks, "Clock", "MHz", 0.000_001, 0),
        _ => return None,
    };
    Some((Channel { group, name, unit, scale, decimals }, base, index))
}

impl Channel {
    fn decode(self, raw: i64) -> Option<f64> {
        let value = raw as f64 * self.scale;
        let valid = match self.group {
            Group::Temperatures => (-100.0..=200.0).contains(&value),
            Group::Fans => (0.0..=100_000.0).contains(&value),
            Group::FanDuty => (0..=255).contains(&raw),
            _ => true,
        };
        valid.then_some(value)
    }
}

/// coretemp's own numbers for its package and cores, as the rest of the CPU rows name them: its
/// "Core 9" is the kernel's ID for what the clocks and loads call Core 4. None leaves the label be.
fn core_name(label: &str, package: Option<u32>, sys: &SystemInfo) -> Option<String> {
    if let Some(id) = label.strip_prefix("Core ") {
        return sys.topology.kernel_core_label(package?, id.parse().ok()?);
    }
    let only_package = sys.topology.kernel_ids.iter().all(|&(p, _)| Some(p) == package);
    (label.starts_with("Package id ") && only_package).then(|| "CPU Package".to_owned())
}

/// What a board wires to an input of its sensor chip: the kernel's label or file for it, the name
/// the board gives it, and the divider in front of it, which the kernel does not know.
type Wiring = &'static [(&'static str, &'static str, f64)];

/// MSI X299 PRO (MS-7B94), NCT6797D: the Windows build's map, matched there against CPU-Z. Its
/// volts per count over the kernel's 8 or 16 mV give the dividers here.
const X299_PRO: Wiring = &[
    ("SYSTIN", "System", 1.0),
    ("CPUTIN", "VRM MOS", 1.0),
    ("AUXTIN0", "PCIE_1", 1.0),
    ("AUXTIN1", "M2_1", 1.0),
    ("AUXTIN2", "M2_2", 1.0),
    ("in0", "VCCIN", 2.0),
    ("in1", "+5V", 5.0),
    ("in3", "+3.3V", 1.0),
    ("in4", "+12V", 12.0),
    ("in7", "3VSB", 1.0),
    ("in8", "VBAT", 1.0),
    ("in12", "DRAM", 2.0),
    ("in13", "CPU Uncore", 1.0),
    ("fan1", "System Fan 1", 1.0),
    ("fan2", "CPU Fan", 1.0),
    ("pwm2", "CPU Fan", 1.0),
];

/// The wiring of `product`'s `chip`, where it has been confirmed on that board.
fn wiring(chip: &str, product: &str) -> Wiring {
    if chip == "nct6797" && product.contains("MS-7B94") { X299_PRO } else { &[] }
}

fn settings_device(
    name: &str,
    path: &Path,
    id: &str,
    sys: &SystemInfo,
    options: Options,
    drives: &[io::Drive],
) -> Option<DeviceInfo> {
    match name {
        "amdgpu" => None, // The AMDGPU telemetry source already owns these channels.
        "coretemp" | "k10temp" | "zenpower" | "cpu_thermal" | "peci_cputemp" | "fam15h_power" => {
            options.hardware.then(|| cpu_device(sys))
        }
        "spd5118" | "jc42" => options.hardware.then(|| {
            let bus_address = path.file_name().and_then(|name| name.to_str());
            let label = bus_address.map_or_else(|| "DIMM sensor".into(), |address| format!("DIMM sensor ({address})"));
            DeviceInfo::new(format!("dimm/{id}"), DeviceKind::Dimm, label).detail(name)
        }),
        "nvme" | "drivetemp" => options.drives.then(|| {
            drives
                .iter()
                .find(|d| d.controller == path)
                .map(|drive| drive.device.clone())
                .unwrap_or_else(|| DeviceInfo::new(format!("drive/{id}"), DeviceKind::Drive, name))
        }),
        _ if path.join("drm").is_dir() => options.gpu.then(|| {
            let pci = path.file_name().and_then(|name| name.to_str()).unwrap_or(name);
            DeviceInfo::new(format!("gpu/{id}"), DeviceKind::Gpu, format!("{name} ({pci})")).detail("Linux hwmon")
        }),
        _ => {
            // PHY sensors can sit below a controller's MDIO bus instead of on the controller.
            // `/sys/devices/virtual` is no controller: its `net` holds every virtual interface
            // (docker0, bridges), and the ACPI thermal zone sits below it.
            if let Some(net) = path
                .ancestors()
                .take_while(|parent| parent.starts_with("/sys/devices"))
                .filter(|parent| *parent != Path::new("/sys/devices/virtual"))
                .map(|parent| parent.join("net"))
                .find(|net| net.is_dir())
            {
                return options.network.then(|| {
                    let interfaces = paths(net);
                    if let [interface] = interfaces.as_slice()
                        && let Some(interface) = interface.file_name().and_then(|name| name.to_str())
                    {
                        return io::network_device(interface);
                    }
                    DeviceInfo::new(format!("net/{id}"), DeviceKind::Network, name)
                });
            }
            options
                .hardware
                .then(|| DeviceInfo::new(format!("board/{id}"), DeviceKind::Board, sys.board_name()).detail(name))
        }
    }
}

/// Nothing loads these by itself, so on most boards the fan, voltage and VRM readings are one command
/// away and nothing says so.
const NO_BOARD_DRIVER: &str = " No driver for the motherboard's sensor chip is loaded, so its fans, voltages and \
     temperatures are missing: try `sudo modprobe nct6775` (most ASUS, ASRock and MSI boards) or `sudo modprobe it87` \
     (most Gigabyte ones), then restart Roch Monitor.";

/// The kernel has no driver for these boards' chip; Roch Monitor reads it itself, when asked to.
const ASK_FOR_BOARD: &str = " The kernel has no driver for this motherboard's sensor chip. Roch Monitor reads it with \
     administrator access: Voltages, then Read board sensors (--board-voltages on the command line).";

impl Hwmon {
    pub(super) fn detect(sys: &SystemInfo, options: Options, out: &mut Batch) -> Option<Self> {
        let drives = if options.drives { io::drives() } else { Vec::new() };
        let chips: Vec<_> = paths("/sys/class/hwmon")
            .into_iter()
            .filter_map(|entry| {
                let name = text(entry.join("name"))?;
                let path = entry.join("device").canonicalize().or_else(|_| entry.canonicalize()).ok()?;
                let stable_path = path.strip_prefix("/sys/devices").unwrap_or(&path);
                let id = format!("{name}/{}", stable_path.display());
                let device = settings_device(&name, &path, &id, sys, options, &drives)?;
                let runtime_status = matches!(device.kind, DeviceKind::Drive | DeviceKind::Gpu)
                    .then(|| path.join("power/runtime_status"));
                let package = (name == "coretemp")
                    .then(|| text(entry.join("temp1_label"))?.strip_prefix("Package id ")?.parse::<u32>().ok())
                    .flatten();
                let board = device.kind == DeviceKind::Board;
                let wiring = if board { wiring(&name, &sys.smbios.board_product) } else { &[] };
                let mut readings: Vec<_> = paths(&entry)
                    .into_iter()
                    .filter_map(|path| {
                        let file = path.file_name()?.to_str()?;
                        let (mut channel, base, index) = channel(file)?;
                        let mut label = text(entry.join(format!("{base}_label")))
                            .unwrap_or_else(|| format!("{} {index}", channel.name));
                        if file.ends_with("_average") {
                            label.push_str(" Average");
                        }
                        let mut source = format!("{name} · {file}");
                        if name == "coretemp"
                            && let Some(ours) = core_name(&label, package, sys)
                            && ours != label
                        {
                            source.push_str(&format!(" · \"{label}\" to the kernel"));
                            label = ours;
                        }
                        if let Some(&(kernel, ours, divider)) =
                            wiring.iter().find(|(kernel, ..)| *kernel == label || *kernel == base)
                        {
                            if kernel == label {
                                source.push_str(&format!(" · \"{label}\" to the kernel"));
                            }
                            if divider != 1.0 {
                                source.push_str(&format!(" × {divider}, the board's divider"));
                            }
                            label = ours.to_owned();
                            channel.scale *= divider;
                        }
                        let info = SensorInfo::new(
                            &device.id,
                            format!("hwmon/{id}/{file}"),
                            channel.group,
                            label,
                            channel.unit,
                            channel.decimals,
                        )
                        .source(source);
                        Some((index.parse::<u32>().ok()?, Reading { info, path, channel, board, seen: false }))
                    })
                    .collect();
                readings.sort_by_key(|(index, reading)| (reading.channel.group, *index));
                let readings: Vec<_> = readings.into_iter().map(|(_, reading)| reading).collect();
                (!readings.is_empty()).then_some(Chip { device, runtime_status, readings })
            })
            .collect();
        if chips.is_empty() {
            out.status("Kernel sensors: no matching channels under /sys/class/hwmon.");
            return None;
        }
        let board = chips.iter().any(|chip| {
            chip.device.kind == DeviceKind::Board
                // Batteries, USB-C ports and USB power supplies have voltages or fans too.
                && !["/power_supply/", "/usb"].iter().any(|other| chip.device.id.contains(other))
                && chip.readings.iter().any(|r| matches!(r.channel.group, Group::Fans | Group::Voltages))
        });
        let mut status = match chips.len() {
            1 => "1 hwmon device.".to_owned(),
            n => format!("{n} hwmon devices."),
        };
        if options.hardware && !board {
            if !board_voltages::supported(sys) {
                status.push_str(NO_BOARD_DRIVER);
            } else if !options.board_voltages {
                status.push_str(ASK_FOR_BOARD);
            }
        }
        Some(Self { chips, status })
    }
}

impl Source for Hwmon {
    fn name(&self) -> &str {
        "Kernel sensors"
    }

    fn poll(&mut self, out: &mut Batch) {
        out.status(self.status.as_str());
        for chip in &mut self.chips {
            let asleep = chip
                .runtime_status
                .as_ref()
                .and_then(text)
                .is_some_and(|s| matches!(s.as_str(), "suspended" | "suspending" | "resuming"));
            let mut show_device = false;
            for reading in &mut chip.readings {
                let value =
                    if asleep { None } else { number(&reading.path).and_then(|raw| reading.channel.decode(raw)) };
                reading.seen |= value.is_some_and(|value| value != 0.0 || !reading.unwired_at_zero());
                if reading.seen {
                    out.put(&reading.info, value.unwrap_or(f64::NAN));
                    show_device = true;
                }
            }
            if show_device {
                out.guest_device(chip.device.clone());
            }
        }
    }
}

impl Reading {
    fn unwired_at_zero(&self) -> bool {
        self.board && matches!(self.channel.group, Group::Temperatures | Group::Voltages)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_x299_pro_names_its_rails_and_undoes_their_dividers() {
        // The kernel's readings on the bench, against the board's own: a 12 V rail reads 0.992 V.
        let map = wiring("nct6797", "X299 PRO (MS-7B94)");
        for (input, millivolts, name, low, high) in [
            ("in0", 1000, "VCCIN", 1.9, 2.1),
            ("in1", 1008, "+5V", 4.9, 5.1),
            ("in3", 3344, "+3.3V", 3.3, 3.4),
            ("in4", 992, "+12V", 11.8, 12.0),
            ("in12", 600, "DRAM", 1.19, 1.21),
            ("in13", 1032, "CPU Uncore", 1.03, 1.04),
        ] {
            let &(_, label, divider) = map.iter().find(|(kernel, ..)| *kernel == input).unwrap();
            assert_eq!(label, name);
            let volts = f64::from(millivolts) / 1000.0 * divider;
            assert!((low..=high).contains(&volts), "{name}: {volts}");
        }
        assert!(wiring("nct6797", "X299 TOMAHAWK (MS-7B05)").is_empty());
        assert!(wiring("nct6798", "X299 PRO (MS-7B94)").is_empty());
    }

    #[test]
    fn hwmon_channels_use_the_kernel_units_and_skip_controls() {
        assert_eq!(channel("temp7_input").and_then(|(c, _, _)| c.decode(45_250)), Some(45.25));
        assert_eq!(channel("in0_input").and_then(|(c, _, _)| c.decode(1200)), Some(1.2));
        assert_eq!(channel("power2_average").and_then(|(c, _, _)| c.decode(3_500_000)), Some(3.5));
        assert_eq!(channel("pwm3").and_then(|(c, _, _)| c.decode(255)), Some(100.0));
        assert!(channel("pwm3_enable").is_none());
        assert!(channel("temp7_crit").is_none());
    }
}
