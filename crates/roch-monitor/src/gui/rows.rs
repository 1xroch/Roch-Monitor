//! The list as drawn: device headings, group headings and sensor rows, flattened, with folding,
//! search and hidden sensors applied. Toolkit-free, like Roch GPU's `telemetry_table`, so the rules
//! can be tested without a window.
//!
//! Every row is the same height, so the scroll area only lays out what is on screen.

use std::collections::{HashMap, HashSet};

use roch_sensors::engine::State;
use roch_sensors::model::{DeviceInfo, DeviceKind, Group};

use crate::report::all_device_rows;

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Device { id: String, kind: DeviceKind, tag: String, name: String, detail: String, collapsed: bool, sensors: usize },
    Group { title: &'static str },
    Sensor { index: usize, depth: u8, children: usize, expanded: bool, hidden: bool },
}

pub struct View<'a> {
    pub search: &'a str,
    /// Show only this group's readings, as the Voltages chip asks, alongside any search.
    pub only: Option<Group>,
    pub hidden: &'a [String],
    pub show_hidden: bool,
    pub collapsed: &'a [String],
    pub expanded: &'a [String],
    pub group_headings: bool,
}

/// The 1-based display rank of `device_id` among all GPUs in display order, when there is more
/// than one GPU. Using display rank rather than `d.order` avoids duplicate "GPU 1" tags when GPUs
/// come from different sources (for example an integrated GPU and a discrete card).
pub fn gpu_number(state: &State, device_id: &str) -> Option<usize> {
    let mut rank = None;
    let mut count = 0usize;
    for d in state.ordered_devices() {
        if d.kind == DeviceKind::Gpu {
            count += 1;
            if d.id == device_id {
                rank = Some(count);
            }
        }
    }
    (count > 1).then_some(rank).flatten()
}

/// The tag ahead of a device's name: "GPU 1" and "GPU 2" when two cards are present.
pub fn device_tag(d: &DeviceInfo, gpu_rank: Option<usize>) -> String {
    match d.kind {
        DeviceKind::Gpu => match gpu_rank {
            Some(n) => format!("{} {n}", d.kind.tag()),
            None => d.kind.tag().to_owned(),
        },
        kind => kind.tag().to_owned(),
    }
}

fn contains_ci(needle_lower: &str, hay: &str) -> bool {
    if needle_lower.is_ascii() {
        let nb = needle_lower.as_bytes();
        let hb = hay.as_bytes();
        return nb.is_empty() || hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb));
    }
    hay.to_lowercase().contains(needle_lower)
}

pub fn build(state: &State, v: &View) -> Vec<Row> {
    let needle = v.search.trim().to_lowercase();
    let searching = !needle.is_empty();
    let ordered = state.ordered_devices();
    let total_gpus = ordered.iter().filter(|d| d.kind == DeviceKind::Gpu).count();
    let mut grouped = all_device_rows(state);
    let hidden_set: HashSet<&str> = v.hidden.iter().map(String::as_str).collect();
    let collapsed_set: HashSet<&str> = v.collapsed.iter().map(String::as_str).collect();
    let expanded_set: HashSet<&str> = v.expanded.iter().map(String::as_str).collect();

    let mut rows = Vec::new();
    let mut gpu_seen = 0usize;
    for d in ordered {
        let gpu_rank = if d.kind == DeviceKind::Gpu {
            gpu_seen += 1;
            (total_gpus > 1).then_some(gpu_seen)
        } else {
            None
        };
        let Some(groups) = grouped.remove(d.id.as_str()) else {
            continue;
        };
        let device_hit = searching
            && (contains_ci(&needle, &d.name)
                || contains_ci(&needle, &device_tag(d, gpu_rank))
                || contains_ci(&needle, &d.detail));
        let mut body = Vec::new();
        let mut count = 0usize;
        for (group, list) in groups {
            if v.only.is_some_and(|only| only != group) {
                continue;
            }
            let group_hit = searching && contains_ci(&needle, group.title());
            let mut children_of: HashMap<&str, Vec<usize>> = HashMap::new();
            let mut present_keys: HashSet<&str> = HashSet::with_capacity(list.len());
            for &i in &list {
                let info = &state.sensors[i].info;
                present_keys.insert(info.key.as_str());
                if let Some(parent) = info.parent.as_deref() {
                    children_of.entry(parent).or_default().push(i);
                }
            }
            let mut entries = Vec::new();
            for &i in &list {
                let r = &state.sensors[i];
                let key = r.info.key.as_str();
                let hidden = hidden_set.contains(key);
                if hidden && !v.show_hidden {
                    continue;
                }
                match r.info.parent.as_deref() {
                    Some(parent) => {
                        let parent_open = expanded_set.contains(parent);
                        let parent_present = present_keys.contains(parent);
                        // A child shows when its parent is open, or when a search names it.
                        let shown = if searching {
                            contains_ci(&needle, &r.info.label) || device_hit || group_hit
                        } else {
                            parent_open || !parent_present
                        };
                        if shown {
                            entries.push(Row::Sensor { index: i, depth: 1, children: 0, expanded: false, hidden });
                        }
                        count += 1;
                    }
                    None => {
                        let kids = children_of.get(key).map(Vec::as_slice).unwrap_or(&[]);
                        let hit = !searching
                            || device_hit
                            || group_hit
                            || contains_ci(&needle, &r.info.label)
                            || contains_ci(&needle, key)
                            || kids.iter().any(|&c| contains_ci(&needle, &state.sensors[c].info.label));
                        if hit {
                            entries.push(Row::Sensor {
                                index: i,
                                depth: 0,
                                children: kids.len(),
                                expanded: expanded_set.contains(key),
                                hidden,
                            });
                        }
                        count += 1;
                    }
                }
            }
            if entries.is_empty() {
                continue;
            }
            if v.group_headings {
                body.push(Row::Group { title: group.title() });
            }
            body.extend(entries);
        }
        if body.is_empty() {
            continue;
        }
        // A search or the Voltages chip opens every device it finds something in.
        let collapsed = !searching && v.only.is_none() && collapsed_set.contains(d.id.as_str());
        rows.push(Row::Device {
            id: d.id.clone(),
            kind: d.kind,
            tag: device_tag(d, gpu_rank),
            name: d.name.clone(),
            detail: d.detail.clone(),
            collapsed,
            sensors: count,
        });
        if !collapsed {
            rows.extend(body);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use roch_sensors::engine::{Batch, Engine, Source};
    use roch_sensors::model::{DeviceInfo, Group, SensorInfo};
    use std::time::{Duration, Instant};

    struct Fixture;

    impl Source for Fixture {
        fn name(&self) -> &str {
            "fixture"
        }
        fn poll(&mut self, out: &mut Batch) {
            out.device(DeviceInfo::new("cpu", DeviceKind::Cpu, "Test CPU"));
            out.device(DeviceInfo::new("board", DeviceKind::Board, "Test Board"));
            let eff = SensorInfo::new("cpu", "clk/eff", Group::Clocks, "Core Effective Clock", "MHz", 0);
            out.put(&eff, 100.0);
            out.put(
                &SensorInfo::new("cpu", "clk/eff0", Group::Clocks, "Core 0 Effective Clock", "MHz", 0)
                    .parent("clk/eff"),
                50.0,
            );
            out.put(&SensorInfo::new("cpu", "temp/max", Group::Temperatures, "Core Max", "°C", 1), 40.0);
            out.put(&SensorInfo::new("board", "fan/cpu", Group::Fans, "CPU Fan", "RPM", 0), 900.0);
        }
    }

    fn state_with_fixture() -> Engine {
        let engine = Engine::start(
            vec![("f".into(), Box::new(|_: &mut Batch| Some(Box::new(Fixture) as Box<dyn Source>)))],
            250,
            8,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.lock().sensors.len() < 4 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        engine
    }

    fn view<'a>(search: &'a str, collapsed: &'a [String], expanded: &'a [String], hidden: &'a [String]) -> View<'a> {
        View { search, only: None, hidden, show_hidden: false, collapsed, expanded, group_headings: true }
    }

    fn sensor_labels(state: &State, rows: &[Row]) -> Vec<String> {
        rows.iter()
            .filter_map(|r| match r {
                Row::Sensor { index, .. } => Some(state.sensors[*index].info.label.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn devices_group_and_fold() {
        let engine = state_with_fixture();
        let st = engine.lock();
        let rows = build(&st, &view("", &[], &[], &[]));
        assert!(matches!(&rows[0], Row::Device { id, .. } if id == "cpu"));
        assert!(matches!(rows[1], Row::Group { title: "TEMPERATURES" }));
        // The per-thread child is folded under its parent until it is opened.
        assert_eq!(sensor_labels(&st, &rows), vec!["Core Max", "Core Effective Clock", "CPU Fan"]);
        let open = vec!["cpu/clk/eff".to_string()];
        let rows = build(&st, &view("", &[], &open, &[]));
        assert_eq!(
            sensor_labels(&st, &rows),
            vec!["Core Max", "Core Effective Clock", "Core 0 Effective Clock", "CPU Fan"]
        );
        let collapsed = vec!["cpu".to_string()];
        let rows = build(&st, &view("", &collapsed, &[], &[]));
        assert_eq!(sensor_labels(&st, &rows), vec!["CPU Fan"]);
    }

    #[test]
    fn search_finds_folded_children_and_hidden_rows_stay_hidden() {
        let engine = state_with_fixture();
        let st = engine.lock();
        // The child a search names shows even folded, with its parent above it for context.
        let rows = build(&st, &view("core 0", &[], &[], &[]));
        assert_eq!(sensor_labels(&st, &rows), vec!["Core Effective Clock", "Core 0 Effective Clock"]);
        let hidden = vec!["board/fan/cpu".to_string()];
        let rows = build(&st, &view("", &[], &[], &hidden));
        assert!(!sensor_labels(&st, &rows).contains(&"CPU Fan".to_string()));
        assert!(
            !rows.iter().any(|r| matches!(r, Row::Device { id, .. } if id == "board")),
            "an empty device is not shown"
        );
    }

    #[test]
    fn multiple_gpus_get_distinct_sequential_tags_even_with_equal_order() {
        struct TwoGpus;
        impl Source for TwoGpus {
            fn name(&self) -> &str {
                "two-gpus"
            }
            fn poll(&mut self, out: &mut Batch) {
                out.device(DeviceInfo::new("gpu_igpu", DeviceKind::Gpu, "AMD Radeon Graphics"));
                out.device(DeviceInfo::new("gpu_dgpu", DeviceKind::Gpu, "NVIDIA RTX 5090"));
                out.put(&SensorInfo::new("gpu_igpu", "temp", Group::Temperatures, "GPU Temp", "°C", 1), 35.0);
                out.put(&SensorInfo::new("gpu_dgpu", "temp", Group::Temperatures, "GPU Temp", "°C", 1), 45.0);
            }
        }
        let engine = Engine::start(
            vec![("g".into(), Box::new(|_: &mut Batch| Some(Box::new(TwoGpus) as Box<dyn Source>)))],
            250,
            8,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.lock().sensors.len() < 2 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        let st = engine.lock();
        let rows = build(&st, &view("", &[], &[], &[]));
        let tags: Vec<String> = rows
            .into_iter()
            .filter_map(|r| match r {
                Row::Device { tag, .. } => Some(tag),
                _ => None,
            })
            .collect();
        assert_eq!(tags, vec!["GPU 1", "GPU 2"]);
        assert_eq!(gpu_number(&st, "gpu_igpu"), Some(1));
        assert_eq!(gpu_number(&st, "gpu_dgpu"), Some(2));
    }
}
