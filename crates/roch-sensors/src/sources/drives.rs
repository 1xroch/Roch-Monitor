//! Drives: temperature from the storage stack, activity and throughput from the performance
//! counters. HWiNFO and HWMonitor both show these; neither needs the driver here.
//!
//! The temperature is what the device reports through IOCTL_STORAGE_QUERY_PROPERTY
//! (StorageDeviceTemperatureProperty), which the in-box NVMe and ATA miniports answer from the
//! drive's own health data. A drive that does not answer gets no temperature row.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::engine::{Batch, Source};
use crate::model::{DeviceInfo, DeviceKind, Group, SensorInfo};
use crate::win::pdh::Query;

const IDLE: usize = 0;
const READ: usize = 1;
const WRITE: usize = 2;

/// Refresh cadence for NVMe SMART/Health log page 0x02 (wear, host reads/writes, hours).
/// Re-emitted from cache on ticks in between so the UI/CSV stay continuous without polling SMART every second.
const HEALTH_REFRESH_INTERVAL: Duration = Duration::from_secs(10);

/// Decoded NVMe SMART / Health Information Log (Log Page 0x02, 512 bytes).
#[derive(Debug, Clone, PartialEq)]
pub struct NvmeHealth {
    pub critical_warning: u8,
    pub composite_temp_c: Option<f64>,
    pub available_spare_pct: f64,
    pub remaining_life_pct: f64,
    pub host_reads_gb: f64,
    pub host_writes_gb: f64,
    pub power_cycles: f64,
    pub power_on_hours: f64,
    pub unsafe_shutdowns: f64,
    pub media_errors: f64,
    pub extra_temps_c: Vec<(u16, f64)>,
}

/// Parse a 512-byte NVMe SMART / Health Information Log (Log Page 0x02).
pub fn parse_nvme_health(log: &[u8]) -> Option<NvmeHealth> {
    if log.len() < 216 {
        return None;
    }
    let u16_le = |off: usize| u16::from_le_bytes([log[off], log[off + 1]]);
    let u128_le = |off: usize| -> u128 {
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&log[off..off + 16]);
        u128::from_le_bytes(bytes)
    };
    let kelvin_to_c = |k: u16| -> Option<f64> {
        if k == 0 {
            return None;
        }
        let c = k as f64 - 273.0;
        (-40.0..=150.0).contains(&c).then_some(c)
    };
    let critical_warning = log[0];
    let composite_temp_c = kelvin_to_c(u16_le(1));
    let available_spare_pct = (log[3].min(100)) as f64;
    let remaining_life_pct = 100u8.saturating_sub(log[5]) as f64;
    // NVMe Data Units Read/Written are reported in units of 1000 × 512 bytes = 512,000 bytes.
    const DATA_UNIT_TO_GIB: f64 = 512_000.0 / (1024.0 * 1024.0 * 1024.0);
    let host_reads_gb = u128_le(32) as f64 * DATA_UNIT_TO_GIB;
    let host_writes_gb = u128_le(48) as f64 * DATA_UNIT_TO_GIB;
    let power_cycles = u128_le(112) as f64;
    let power_on_hours = u128_le(128) as f64;
    let unsafe_shutdowns = u128_le(144) as f64;
    let media_errors = u128_le(160) as f64;
    let mut extra_temps_c = Vec::new();
    for i in 0..8usize {
        if let Some(c) = kelvin_to_c(u16_le(200 + i * 2)) {
            extra_temps_c.push(((i + 1) as u16, c));
        }
    }
    Some(NvmeHealth {
        critical_warning,
        composite_temp_c,
        available_spare_pct,
        remaining_life_pct,
        host_reads_gb,
        host_writes_gb,
        power_cycles,
        power_on_hours,
        unsafe_shutdowns,
        media_errors,
        extra_temps_c,
    })
}

#[derive(Debug, Clone)]
struct Drive {
    number: u32,
    device: DeviceInfo,
    letters: String,
    sensors: usize,
    nvme: bool,
    health_supported: bool,
    last_health: Option<(NvmeHealth, Instant)>,
}

pub struct Drives {
    drives: Vec<Drive>,
    query: Option<Query>,
}

/// What the storage stack says a drive is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Identity {
    pub product: String,
    pub serial: String,
    pub bus: &'static str,
    pub removable: bool,
}

pub fn bus_name(bus: i32) -> &'static str {
    match bus {
        1 => "SCSI",
        3 => "ATA",
        7 => "USB",
        8 => "RAID",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        14 => "Virtual",
        15 => "Storage Spaces",
        17 => "NVMe",
        _ => "",
    }
}

#[cfg(windows)]
mod imp {
    use super::{Identity, NvmeHealth, parse_nvme_health};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, ProtocolTypeNvme, STORAGE_DEVICE_DESCRIPTOR,
        STORAGE_PROPERTY_QUERY, STORAGE_PROTOCOL_DATA_DESCRIPTOR, STORAGE_PROTOCOL_SPECIFIC_DATA,
        STORAGE_TEMPERATURE_DATA_DESCRIPTOR, STORAGE_TEMPERATURE_INFO, StorageAdapterProtocolSpecificProperty,
        StorageDeviceProperty, StorageDeviceProtocolSpecificProperty, StorageDeviceTemperatureProperty,
    };

    pub struct Handle(pub HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: our own handle.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    /// Open a drive for property queries only: no read or write access is asked for.
    pub fn open(number: u32) -> Option<Handle> {
        let path: Vec<u16> = format!("\\\\.\\PhysicalDrive{number}").encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: a plain CreateFileW with zero access rights.
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        (h != INVALID_HANDLE_VALUE && !h.is_null()).then_some(Handle(h))
    }

    fn query(h: &Handle, property: i32, out: &mut [u8]) -> Option<usize> {
        let q = STORAGE_PROPERTY_QUERY {
            PropertyId: property,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut got = 0u32;
        // SAFETY: input and output buffers are ours and sized as passed.
        let ok = unsafe {
            DeviceIoControl(
                h.0,
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&q as *const STORAGE_PROPERTY_QUERY).cast(),
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                out.as_mut_ptr().cast(),
                out.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(got as usize)
    }

    pub fn identity(h: &Handle) -> Option<Identity> {
        let mut buf = vec![0u8; 1024];
        let got = query(h, StorageDeviceProperty, &mut buf)?;
        if got < std::mem::size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
            return None;
        }
        // SAFETY: the buffer holds at least one descriptor; it is read unaligned.
        let d: STORAGE_DEVICE_DESCRIPTOR = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast()) };
        let text = |offset: u32| -> String {
            let o = offset as usize;
            if o == 0 || o >= got {
                return String::new();
            }
            let end = buf[o..got].iter().position(|&b| b == 0).map_or(got, |p| o + p);
            String::from_utf8_lossy(&buf[o..end]).trim().to_owned()
        };
        let vendor = text(d.VendorIdOffset);
        let product = text(d.ProductIdOffset);
        let product =
            if vendor.is_empty() || product.starts_with(&vendor) { product } else { format!("{vendor} {product}") };
        Some(Identity {
            product,
            serial: text(d.SerialNumberOffset),
            bus: super::bus_name(d.BusType),
            removable: d.RemovableMedia != 0,
        })
    }

    /// Every temperature the drive reports, composite first. Empty when it reports none.
    /// Each temperature the drive reports, with the index the driver gives it.
    pub fn temperatures(h: &Handle) -> Vec<(u16, f64)> {
        let mut buf = vec![0u64; 64];
        let bytes = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8) };
        let Some(got) = query(h, StorageDeviceTemperatureProperty, bytes) else { return Vec::new() };
        let head = std::mem::offset_of!(STORAGE_TEMPERATURE_DATA_DESCRIPTOR, TemperatureInfo);
        let entry = std::mem::size_of::<STORAGE_TEMPERATURE_INFO>();
        if got < head {
            return Vec::new();
        }
        let base = buf.as_ptr() as *const u8;
        // SAFETY: the buffer is longer than one descriptor, and zeroed past what the driver wrote.
        let d: STORAGE_TEMPERATURE_DATA_DESCRIPTOR = unsafe { std::ptr::read_unaligned(base.cast()) };
        let count = (d.InfoCount as usize).min((got - head) / entry);
        (0..count)
            .map(|i| {
                // SAFETY: inside the byte count the driver returned. The entries run on past the
                // one-element array the descriptor declares, so each is read through a pointer
                // derived from the whole buffer, not from a borrow of that array, which covers one.
                let t: STORAGE_TEMPERATURE_INFO =
                    unsafe { std::ptr::read_unaligned(base.add(head + i * entry).cast()) };
                (t.Index, t.Temperature as f64)
            })
            .collect()
    }

    /// Query NVMe SMART / Health Information Log (Log Page 0x02) via the Windows in-box storage
    /// stack (`IOCTL_STORAGE_QUERY_PROPERTY`), trying adapter-level then device-level protocol
    /// queries. Works with zero read/write access rights (no admin needed).
    pub fn nvme_health(h: &Handle) -> Option<NvmeHealth> {
        const PAYLOAD: usize = 512;
        const NVME_DATA_TYPE_LOG_PAGE: u32 = 2;
        const NVME_LOG_PAGE_HEALTH_INFO: u32 = 2;
        let query_hdr = std::mem::offset_of!(STORAGE_PROPERTY_QUERY, AdditionalParameters);
        let spec_size = std::mem::size_of::<STORAGE_PROTOCOL_SPECIFIC_DATA>();
        let desc_hdr = std::mem::offset_of!(STORAGE_PROTOCOL_DATA_DESCRIPTOR, ProtocolSpecificData);
        let buf_len = query_hdr.max(desc_hdr) + spec_size + PAYLOAD;

        for prop_id in [StorageAdapterProtocolSpecificProperty, StorageDeviceProtocolSpecificProperty] {
            let mut buf = vec![0u8; buf_len];
            // SAFETY: `buf` is sized to hold the query header + protocol-specific descriptor + 512-byte payload.
            unsafe {
                let q = buf.as_mut_ptr() as *mut STORAGE_PROPERTY_QUERY;
                (*q).PropertyId = prop_id;
                (*q).QueryType = PropertyStandardQuery;
                let spec = buf.as_mut_ptr().add(query_hdr) as *mut STORAGE_PROTOCOL_SPECIFIC_DATA;
                (*spec).ProtocolType = ProtocolTypeNvme;
                (*spec).DataType = NVME_DATA_TYPE_LOG_PAGE;
                (*spec).ProtocolDataRequestValue = NVME_LOG_PAGE_HEALTH_INFO;
                (*spec).ProtocolDataRequestSubValue = 0;
                (*spec).ProtocolDataOffset = spec_size as u32;
                (*spec).ProtocolDataLength = PAYLOAD as u32;
            }
            let mut got = 0u32;
            // SAFETY: input and output share our own buffer sized `buf.len()`.
            let ok = unsafe {
                DeviceIoControl(
                    h.0,
                    IOCTL_STORAGE_QUERY_PROPERTY,
                    buf.as_ptr().cast(),
                    buf.len() as u32,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || (got as usize) < desc_hdr + spec_size {
                continue;
            }
            // SAFETY: driver succeeded and wrote at least the protocol descriptor header.
            let (data_off, data_len) = unsafe {
                let desc = std::ptr::read_unaligned(buf.as_ptr().cast::<STORAGE_PROTOCOL_DATA_DESCRIPTOR>());
                (
                    desc_hdr.saturating_add(desc.ProtocolSpecificData.ProtocolDataOffset as usize),
                    desc.ProtocolSpecificData.ProtocolDataLength as usize,
                )
            };
            if data_off < buf.len() && data_len >= 216 {
                let end = data_off.saturating_add(data_len).min(buf.len());
                if let Some(health) = parse_nvme_health(&buf[data_off..end]) {
                    return Some(health);
                }
            }
        }
        None
    }
}

/// A drive temperature's row name. NVMe drives report the controller's composite temperature at
/// index 0 and each of their own sensors at its number (the NVMe health log's Composite
/// Temperature and Temperature Sensor 1-8); HWiNFO shows the same three on a 990 PRO as
/// "Drive Temperature", "2" and "3", which does not say which is which. Other buses keep the
/// plain numbering by position.
pub fn temperature_label(nvme: bool, position: usize, index: u16) -> String {
    match (nvme, index) {
        (true, 0) => "Composite Temperature".to_owned(),
        (true, n @ 1..=8) => format!("Temperature Sensor {n}"),
        _ if position == 0 => "Drive Temperature".to_owned(),
        _ => format!("Drive Temperature {}", position + 1),
    }
}

/// "0 C:" -> (0, "C:"); "1 D: E:" -> (1, "D: E:").
pub fn parse_disk_instance(name: &str) -> Option<(u32, String)> {
    let mut parts = name.splitn(2, ' ');
    let number = parts.next()?.parse().ok()?;
    Some((number, parts.next().unwrap_or("").trim().to_owned()))
}

impl Drives {
    pub fn detect(out: &mut Batch) -> Option<Drives> {
        let mut drives = Vec::new();
        #[cfg(windows)]
        for number in 0..32u32 {
            let Some(h) = imp::open(number) else { continue };
            let Some(id) = imp::identity(&h) else { continue };
            if id.bus == "Virtual" || id.bus == "Storage Spaces" {
                continue;
            }
            let name = if id.product.is_empty() { format!("Drive {number}") } else { id.product.clone() };
            let detail = [id.bus.to_owned(), format!("disk {number}")]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ");
            let nvme = id.bus == "NVMe";
            let initial_health = if nvme { imp::nvme_health(&h).map(|hl| (hl, Instant::now())) } else { None };
            drives.push(Drive {
                number,
                device: DeviceInfo::new(format!("drive{number}"), DeviceKind::Drive, name).detail(detail).order(number),
                letters: String::new(),
                sensors: imp::temperatures(&h).len(),
                nvme,
                health_supported: initial_health.is_some(),
                last_health: initial_health,
            });
        }
        if drives.is_empty() {
            out.status("Drives: none could be opened for a property query.");
            return None;
        }
        let mut query = Query::open(&[
            r"\PhysicalDisk(*)\% Idle Time",
            r"\PhysicalDisk(*)\Disk Read Bytes/sec",
            r"\PhysicalDisk(*)\Disk Write Bytes/sec",
        ]);
        if let Some(q) = query.as_mut() {
            q.collect();
        }
        Some(Drives { drives, query })
    }
}

impl Source for Drives {
    fn name(&self) -> &str {
        "Drives"
    }

    fn warmup_interval(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_millis(230))
    }

    fn poll(&mut self, out: &mut Batch) {
        let mut letters: HashMap<u32, String> = HashMap::new();
        let mut counters: HashMap<u32, [f64; 3]> = HashMap::new();
        if let Some(q) = self.query.as_mut()
            && q.collect()
        {
            for (index, slot) in [(IDLE, 0usize), (READ, 1), (WRITE, 2)] {
                for (name, value) in q.array(index) {
                    if let Some((n, l)) = parse_disk_instance(&name) {
                        letters.insert(n, l);
                        counters.entry(n).or_insert([f64::NAN; 3])[slot] = value;
                    }
                }
            }
        }
        out.status(format!(
            "Drives: {} found; temperature from the storage stack, activity from the PhysicalDisk counters.",
            self.drives.len()
        ));
        for d in &mut self.drives {
            if let Some(l) = letters.get(&d.number).filter(|l| !l.is_empty()) {
                d.letters.clone_from(l);
            }
            let mut device = d.device.clone();
            if !d.letters.is_empty() {
                device.detail = format!("{} · {}", device.detail, d.letters);
            }
            let dev = device.id.clone();
            out.device(device);
            #[cfg(windows)]
            let handle = if d.sensors > 0 || d.health_supported { imp::open(d.number) } else { None };
            #[cfg(windows)]
            if d.sensors > 0 {
                if let Some(h) = handle.as_ref() {
                    let temps = imp::temperatures(h);
                    for (i, (index, t)) in temps.iter().copied().enumerate() {
                        let label = temperature_label(d.nvme, i, index);
                        let t = if (-40.0..=150.0).contains(&t) && t != 0.0 { t } else { f64::NAN };
                        out.put(
                            &SensorInfo::new(&dev, format!("temp{i}"), Group::Temperatures, label, "°C", 0)
                                .source("IOCTL_STORAGE_QUERY_PROPERTY, StorageDeviceTemperatureProperty"),
                            t,
                        );
                    }
                    for i in temps.len()..d.sensors {
                        out.value(format!("{dev}/temp{i}"), f64::NAN);
                    }
                } else {
                    for i in 0..d.sensors {
                        out.value(format!("{dev}/temp{i}"), f64::NAN);
                    }
                }
            }
            #[cfg(windows)]
            if d.health_supported {
                let stale = d.last_health.as_ref().is_none_or(|(_, at)| at.elapsed() >= HEALTH_REFRESH_INTERVAL);
                if stale
                    && let Some(h) = handle.as_ref()
                    && let Some(hl) = imp::nvme_health(h)
                {
                    d.last_health = Some((hl, Instant::now()));
                }
                if let Some((hl, _)) = d.last_health.as_ref() {
                    const SRC: &str = "NVMe SMART / Health Information Log (0x02)";
                    if d.sensors == 0 {
                        let mut fallback_temps: Vec<(u16, f64)> = Vec::new();
                        if let Some(c) = hl.composite_temp_c {
                            fallback_temps.push((0, c));
                        }
                        fallback_temps.extend_from_slice(&hl.extra_temps_c);
                        for (i, (index, c)) in fallback_temps.into_iter().enumerate() {
                            let label = temperature_label(true, i, index);
                            out.put(
                                &SensorInfo::new(&dev, format!("temp{i}"), Group::Temperatures, label, "°C", 0)
                                    .source(SRC),
                                c,
                            );
                        }
                    }
                    out.put(
                        &SensorInfo::new(&dev, "health/remaining", Group::Health, "Remaining Life", "%", 0).source(SRC),
                        hl.remaining_life_pct,
                    );
                    out.put(
                        &SensorInfo::new(&dev, "health/spare", Group::Health, "Available Spare", "%", 0).source(SRC),
                        hl.available_spare_pct,
                    );
                    out.put(
                        &SensorInfo::new(&dev, "data/read", Group::Data, "Total Host Reads", "GB", 1).source(SRC),
                        hl.host_reads_gb,
                    );
                    out.put(
                        &SensorInfo::new(&dev, "data/written", Group::Data, "Total Host Writes", "GB", 1).source(SRC),
                        hl.host_writes_gb,
                    );
                    out.put(
                        &SensorInfo::new(&dev, "health/hours", Group::Health, "Power-On Hours", "h", 0).source(SRC),
                        hl.power_on_hours,
                    );
                    out.put(
                        &SensorInfo::new(&dev, "health/cycles", Group::Health, "Power Cycles", "", 0).source(SRC),
                        hl.power_cycles,
                    );
                    out.put(
                        &SensorInfo::new(&dev, "health/unsafe_shutdowns", Group::Health, "Unsafe Shutdowns", "", 0)
                            .source(SRC),
                        hl.unsafe_shutdowns,
                    );
                    out.put(
                        &SensorInfo::new(&dev, "err/media", Group::Errors, "Media / Data Integrity Errors", "", 0)
                            .source(SRC),
                        hl.media_errors,
                    );
                    out.put(
                        &SensorInfo::new(
                            &dev,
                            "limit/critical_warning",
                            Group::Limiters,
                            "Critical Warning",
                            "state",
                            0,
                        )
                        .source(SRC),
                        if hl.critical_warning != 0 { 1.0 } else { 0.0 },
                    );
                }
            }
            if let Some(c) = counters.get(&d.number) {
                out.put(
                    &SensorInfo::new(&dev, "load/activity", Group::Load, "Total Activity", "%", 1)
                        .source("100 − \\PhysicalDisk\\% Idle Time"),
                    (100.0 - c[0]).clamp(0.0, 100.0),
                );
                const MB: f64 = 1024.0 * 1024.0;
                out.put(
                    &SensorInfo::new(&dev, "rate/read", Group::Throughput, "Read Rate", "MB/s", 2)
                        .source("\\PhysicalDisk\\Disk Read Bytes/sec"),
                    c[1] / MB,
                );
                out.put(
                    &SensorInfo::new(&dev, "rate/write", Group::Throughput, "Write Rate", "MB/s", 2)
                        .source("\\PhysicalDisk\\Disk Write Bytes/sec"),
                    c[2] / MB,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_instances_name_their_number_and_letters() {
        assert_eq!(parse_disk_instance("0 C:"), Some((0, "C:".into())));
        assert_eq!(parse_disk_instance("1 D: E:"), Some((1, "D: E:".into())));
        assert_eq!(parse_disk_instance("_Total"), None);
        assert_eq!(bus_name(17), "NVMe");
    }

    #[test]
    fn nvme_temperatures_are_named_as_the_health_log_names_them() {
        assert_eq!(temperature_label(true, 0, 0), "Composite Temperature");
        assert_eq!(temperature_label(true, 1, 1), "Temperature Sensor 1");
        // The driver lists only the sensors a drive has: the index, not the position, names it.
        assert_eq!(temperature_label(true, 1, 2), "Temperature Sensor 2");
        assert_eq!(temperature_label(true, 3, 9), "Drive Temperature 4", "outside the log's 1-8");
        assert_eq!(temperature_label(false, 0, 0), "Drive Temperature");
        assert_eq!(temperature_label(false, 1, 1), "Drive Temperature 2");
    }

    #[test]
    fn nvme_health_log_decodes_smart_fields() {
        let mut log = vec![0u8; 512];
        log[0] = 0x00; // critical warning
        log[1..3].copy_from_slice(&323u16.to_le_bytes()); // 50 C
        log[3] = 100; // available spare 100%
        log[5] = 2; // percentage used 2% -> 98% remaining life
        log[32..48].copy_from_slice(&26_172_457u128.to_le_bytes()); // ~12480 GiB read
        log[48..64].copy_from_slice(&30_921_719u128.to_le_bytes()); // ~14744.6 GiB written
        log[112..128].copy_from_slice(&1775u128.to_le_bytes()); // power cycles
        log[128..144].copy_from_slice(&2170u128.to_le_bytes()); // power-on hours
        log[144..160].copy_from_slice(&1075u128.to_le_bytes()); // unsafe shutdowns
        log[160..176].copy_from_slice(&0u128.to_le_bytes()); // media errors
        log[200..202].copy_from_slice(&318u16.to_le_bytes()); // Temp Sensor 1 = 45 C
        let hl = parse_nvme_health(&log).unwrap();
        assert_eq!(hl.critical_warning, 0);
        assert_eq!(hl.composite_temp_c, Some(50.0));
        assert_eq!(hl.available_spare_pct, 100.0);
        assert_eq!(hl.remaining_life_pct, 98.0);
        assert!((hl.host_reads_gb - 12480.0).abs() < 0.2);
        assert!((hl.host_writes_gb - 14744.6).abs() < 0.2);
        assert_eq!(hl.power_cycles, 1775.0);
        assert_eq!(hl.power_on_hours, 2170.0);
        assert_eq!(hl.unsafe_shutdowns, 1075.0);
        assert_eq!(hl.media_errors, 0.0);
        assert_eq!(hl.extra_temps_c, vec![(1, 45.0)]);

        // Over-100% wear clamps remaining life to 0%, and short logs are rejected.
        log[5] = 105;
        assert_eq!(parse_nvme_health(&log).unwrap().remaining_life_pct, 0.0);
        assert!(parse_nvme_health(&log[..100]).is_none());
    }
}
