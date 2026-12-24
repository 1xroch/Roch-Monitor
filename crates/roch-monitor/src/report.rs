//! Everything the monitor is showing, as text or JSON: the command line's `--dump`, and the
//! window's Save report (HWMonitor's "Save monitoring data").

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use roch_sensors::engine::State;
use roch_sensors::model::{Group, format_value};
use roch_sensors::system::SystemInfo;

pub fn hms(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

fn order_group(state: &State, indices: Vec<usize>) -> Vec<usize> {
    let mut children_of: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut roots = Vec::new();
    for &i in &indices {
        match state.sensors[i].info.parent.as_deref() {
            Some(parent) => children_of.entry(parent).or_default().push(i),
            None => roots.push(i),
        }
    }
    let mut ordered = Vec::with_capacity(indices.len());
    for i in roots {
        ordered.push(i);
        if let Some(kids) = children_of.remove(state.sensors[i].info.key.as_str()) {
            ordered.extend(kids);
        }
    }
    // Orphans (a child whose parent is in another group) go last in declaration order.
    if !children_of.is_empty() {
        for &i in &indices {
            if let Some(parent) = state.sensors[i].info.parent.as_deref()
                && children_of.contains_key(parent)
            {
                ordered.push(i);
            }
        }
    }
    ordered
}

/// Every device's sensors, grouped and in declaration order, in one pass over `state.sensors`.
pub fn all_device_rows(state: &State) -> HashMap<&str, Vec<(Group, Vec<usize>)>> {
    let mut by_device: HashMap<&str, BTreeMap<Group, Vec<usize>>> = HashMap::new();
    for (i, row) in state.sensors.iter().enumerate() {
        by_device.entry(row.info.device.as_str()).or_default().entry(row.info.group).or_default().push(i);
    }
    by_device
        .into_iter()
        .map(|(device, groups)| {
            let ordered = groups.into_iter().map(|(g, list)| (g, order_group(state, list))).collect();
            (device, ordered)
        })
        .collect()
}

pub fn text(state: &State, sys: &SystemInfo) -> String {
    let mut s = String::new();
    let now = chrono::Local::now();
    let _ = writeln!(s, "Roch Monitor {} — {}", env!("CARGO_PKG_VERSION"), now.format("%Y-%m-%d %H:%M:%S"));
    let _ = writeln!(s, "{}", "=".repeat(100));
    let _ = writeln!(s, "Computer   {}", sys.computer);
    let _ = writeln!(s, "OS         {}", sys.os);
    let _ = writeln!(s, "CPU        {}", sys.cpu_name());
    let _ = writeln!(s, "Board      {}", sys.board_name());
    if !sys.smbios.bios_version.is_empty() {
        let _ =
            writeln!(s, "BIOS       {} {} ({})", sys.smbios.bios_vendor, sys.smbios.bios_version, sys.smbios.bios_date);
    }
    let _ = writeln!(s, "Memory     {}", sys.memory_summary());
    let _ =
        writeln!(s, "Running    {} since the statistics were last reset", hms(state.stats_since.elapsed().as_secs()));
    let _ = writeln!(s);
    let _ = writeln!(s, "{:<44}{:>14}{:>14}{:>14}{:>14}", "Sensor", "Current", "Minimum", "Maximum", "Average");
    let mut grouped = all_device_rows(state);
    for d in state.ordered_devices() {
        let Some(rows) = grouped.remove(d.id.as_str()) else {
            continue;
        };
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(s);
        let detail = if d.detail.is_empty() { String::new() } else { format!(" — {}", d.detail) };
        let _ = writeln!(s, "[{}] {}{}", d.kind.tag(), d.name, detail);
        for (group, list) in rows {
            let _ = writeln!(s, "  {}", group.title());
            for i in list {
                let r = &state.sensors[i];
                let (u, dp) = (r.info.unit.as_str(), r.info.decimals);
                let indent = if r.info.parent.is_some() { "      " } else { "    " };
                let mut label = format!("{indent}{}", r.info.label);
                if label.chars().count() > 43 {
                    label = label.chars().take(42).collect::<String>() + "…";
                }
                let _ = writeln!(
                    s,
                    "{:<44}{:>14}{:>14}{:>14}{:>14}",
                    label,
                    format_value(r.stat.current, u, dp),
                    format_value(r.stat.minimum, u, dp),
                    format_value(r.stat.maximum, u, dp),
                    format_value(r.stat.average(), u, dp)
                );
            }
        }
    }
    let _ = writeln!(s);
    let _ = writeln!(s, "Sources");
    let width = state.sources.iter().map(|src| src.name.chars().count()).max().unwrap_or(0).max(12) + 2;
    let _ = writeln!(s, "  {:<width$}{}", "Drivers", roch_sensors::hw::drivers_summary());
    for src in &state.sources {
        let took =
            if src.polls > 0 { format!(" [{:.1} ms]", src.last_poll.as_secs_f64() * 1000.0) } else { String::new() };
        let _ = writeln!(s, "  {:<width$}{}{}", src.name, src.status, took);
    }
    s
}

pub fn json(state: &State, sys: &SystemInfo) -> serde_json::Value {
    let num = |v: f64| if v.is_finite() { serde_json::json!(v) } else { serde_json::Value::Null };
    let mut grouped = all_device_rows(state);
    let devices: Vec<serde_json::Value> = state
        .ordered_devices()
        .into_iter()
        .map(|d| {
            let sensors: Vec<serde_json::Value> = grouped
                .remove(d.id.as_str())
                .unwrap_or_default()
                .into_iter()
                .flat_map(|(_, list)| list)
                .map(|i| {
                    let r = &state.sensors[i];
                    serde_json::json!({
                        "key": r.info.key,
                        "label": r.info.label,
                        "group": r.info.group.title(),
                        "unit": r.info.unit,
                        "current": num(r.stat.current),
                        "minimum": num(r.stat.minimum),
                        "maximum": num(r.stat.maximum),
                        "average": num(r.stat.average()),
                        "parent": r.info.parent,
                        "source": r.info.source,
                    })
                })
                .collect();
            serde_json::json!({"id": d.id, "kind": d.kind.tag(), "name": d.name, "detail": d.detail, "sensors": sensors})
        })
        .collect();
    let sources: Vec<serde_json::Value> = state
        .sources
        .iter()
        .map(|s| serde_json::json!({"name": s.name, "status": s.status, "polls": s.polls, "last_poll_ms": s.last_poll.as_secs_f64() * 1000.0}))
        .collect();
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "computer": sys.computer,
        "os": sys.os,
        "cpu": sys.cpu_name(),
        "board": sys.board_name(),
        "memory": sys.memory_summary(),
        "running_seconds": state.stats_since.elapsed().as_secs(),
        "devices": devices,
        "sources": sources,
    })
}
