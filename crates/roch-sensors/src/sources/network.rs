//! Network adapters: current download and upload rate, and what has moved since the monitor
//! started, from the interface counters (GetIfTable2). Physical adapters that are up, only:
//! the loopback, the virtual switches and the filter drivers stacked on a real adapter are not
//! separate networks.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::engine::{Batch, Source};
use crate::model::{DeviceInfo, DeviceKind, Group, SensorInfo};

#[derive(Debug, Clone, PartialEq)]
pub struct Interface {
    pub luid: u64,
    pub alias: String,
    pub description: String,
    pub in_octets: u64,
    pub out_octets: u64,
    /// `None` where the adapter does not know its speed.
    pub link_mbps: Option<f64>,
}

/// A link speed in bits per second as megabits, or `None` for the NDIS_LINK_SPEED_UNKNOWN (all
/// ones) an adapter reports when it cannot tell, and for zero.
pub fn link_mbps(bits_per_second: u64) -> Option<f64> {
    (bits_per_second != 0 && bits_per_second != u64::MAX).then_some(bits_per_second as f64 / 1_000_000.0)
}

#[cfg(windows)]
pub fn interfaces() -> Vec<Interface> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2};
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: GetIfTable2 allocates the table; it is read within NumEntries and freed.
    unsafe {
        if GetIfTable2(&mut table) != 0 || table.is_null() {
            return Vec::new();
        }
        let n = (*table).NumEntries as usize;
        // The rows run on past the one-element array the struct declares, so they are reached
        // through a raw pointer to that field: `Table.as_ptr()` would borrow the array, whose
        // one row is all a pointer derived from it may read.
        let rows = std::slice::from_raw_parts((&raw const (*table).Table).cast::<MIB_IF_ROW2>(), n);
        let wide = |w: &[u16]| {
            let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
            String::from_utf16_lossy(&w[..end])
        };
        let mut out = Vec::new();
        for r in rows {
            let flags = r.InterfaceAndOperStatusFlags._bitfield;
            let hardware = flags & 0x01 != 0;
            let filter = flags & 0x02 != 0;
            // IF_TYPE_SOFTWARE_LOOPBACK = 24; IfOperStatusUp = 1.
            if !hardware || filter || r.Type == 24 || r.OperStatus != 1 {
                continue;
            }
            out.push(Interface {
                luid: r.InterfaceLuid.Value,
                alias: wide(&r.Alias),
                description: wide(&r.Description),
                in_octets: r.InOctets,
                out_octets: r.OutOctets,
                link_mbps: link_mbps(r.ReceiveLinkSpeed),
            });
        }
        FreeMibTable(table as *const _);
        out
    }
}

#[cfg(not(windows))]
pub fn interfaces() -> Vec<Interface> {
    Vec::new()
}

struct Seen {
    first: (u64, u64),
    last: (u64, u64, Instant),
}

pub struct Network {
    seen: HashMap<u64, Seen>,
    declared: HashSet<u64>,
}

impl Network {
    pub fn new() -> Network {
        let now = Instant::now();
        let seen = interfaces()
            .into_iter()
            .map(|i| (i.luid, Seen { first: (i.in_octets, i.out_octets), last: (i.in_octets, i.out_octets, now) }))
            .collect();
        Network { seen, declared: HashSet::new() }
    }
}

impl Default for Network {
    fn default() -> Self {
        Self::new()
    }
}

impl Source for Network {
    fn name(&self) -> &str {
        "Network"
    }

    fn warmup_interval(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_millis(230))
    }

    fn poll(&mut self, out: &mut Batch) {
        let now = Instant::now();
        let list = interfaces();
        out.status(format!("Network: {} adapter(s) up, from the interface counters.", list.len()));
        let mut active: HashSet<u64> = HashSet::with_capacity(list.len());
        for (n, i) in list.iter().enumerate() {
            active.insert(i.luid);
            self.declared.insert(i.luid);
            let dev = format!("net-{:x}", i.luid);
            let detail = match i.link_mbps {
                Some(mbps) if mbps >= 1000.0 => format!("{} · {:.1} Gbps", i.description, mbps / 1000.0),
                Some(mbps) => format!("{} · {:.0} Mbps", i.description, mbps),
                None => i.description.clone(),
            };
            out.device(DeviceInfo::new(&dev, DeviceKind::Network, i.alias.clone()).detail(detail).order(n as u32));
            let seen = self
                .seen
                .entry(i.luid)
                .or_insert(Seen { first: (i.in_octets, i.out_octets), last: (i.in_octets, i.out_octets, now) });
            let secs = now.duration_since(seen.last.2).as_secs_f64();
            let (down, up) = if secs > 0.05 {
                (
                    i.in_octets.saturating_sub(seen.last.0) as f64 / 1024.0 / secs,
                    i.out_octets.saturating_sub(seen.last.1) as f64 / 1024.0 / secs,
                )
            } else {
                (f64::NAN, f64::NAN)
            };
            seen.last = (i.in_octets, i.out_octets, now);
            const MB: f64 = 1024.0 * 1024.0;
            let total_down = i.in_octets.saturating_sub(seen.first.0) as f64 / MB;
            let total_up = i.out_octets.saturating_sub(seen.first.1) as f64 / MB;
            out.put(&SensorInfo::new(&dev, "rate/down", Group::Throughput, "Download Rate", "KB/s", 1), down);
            out.put(&SensorInfo::new(&dev, "rate/up", Group::Throughput, "Upload Rate", "KB/s", 1), up);
            out.put(&SensorInfo::new(&dev, "total/down", Group::Data, "Downloaded (session)", "MB", 1), total_down);
            out.put(&SensorInfo::new(&dev, "total/up", Group::Data, "Uploaded (session)", "MB", 1), total_up);
        }
        // Clear current rates on previously-seen adapters that went down so they do not stay
        // frozen at their last active throughput.
        for &luid in &self.declared {
            if !active.contains(&luid) {
                let dev = format!("net-{luid:x}");
                out.value(format!("{dev}/rate/down"), f64::NAN);
                out.value(format!("{dev}/rate/up"), f64::NAN);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn interfaces_are_listed_without_loopback() {
        for i in super::interfaces() {
            assert!(!i.alias.to_lowercase().contains("loopback"));
        }
    }

    #[test]
    fn an_unknown_link_speed_is_no_speed() {
        assert_eq!(super::link_mbps(2_500_000_000), Some(2500.0));
        assert_eq!(super::link_mbps(u64::MAX), None, "NDIS_LINK_SPEED_UNKNOWN");
        assert_eq!(super::link_mbps(0), None);
    }
}
