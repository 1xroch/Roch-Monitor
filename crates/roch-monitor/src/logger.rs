//! CSV logging, the way HWiNFO logs: one row per interval, one column per sensor, the columns fixed
//! when logging starts so a spreadsheet can read the whole file.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use roch_sensors::engine::Shared;
use roch_sensors::model::format_plain;

pub struct CsvLogger {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    rows: Arc<AtomicU64>,
    path: PathBuf,
}

/// Quote a CSV field when it needs it.
fn field(s: &str) -> String {
    if s.contains([',', '"', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_owned() }
}

/// Where logs go by default: Documents\Roch Monitor.
pub fn default_directory() -> PathBuf {
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let base = std::env::var_os(home).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    base.join("Documents").join("Roch Monitor")
}

/// When the next row is due: one interval after the last was due, which keeps the rows on their
/// schedule however long each write takes. A whole interval or more behind (the machine slept,
/// Modern Standby froze the process, the disk stalled), the schedule starts again from now: one row
/// for the moment the logger woke, not every missed one written back to back with the same readings.
fn next_row(due: Instant, interval: Duration, now: Instant) -> Instant {
    let next = due + interval;
    if next <= now { now } else { next }
}

pub fn timestamped_name() -> String {
    format!("RochMonitor_{}.csv", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"))
}

impl CsvLogger {
    /// Start writing to `path`. `skip` are sensor keys left out (the ones hidden in the window).
    pub fn start(shared: Arc<Shared>, path: &Path, skip: &[String]) -> std::io::Result<CsvLogger> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = BufWriter::new(File::create(path)?);
        let columns: Vec<(usize, u8)> = {
            let st = shared.lock();
            let mut header = vec!["Date".to_owned(), "Time".to_owned()];
            let mut cols = Vec::new();
            let devices = st.ordered_devices();
            for d in &devices {
                let name = if devices.iter().any(|other| other.id != d.id && other.name == d.name) {
                    format!("{} ({})", d.name, d.id)
                } else {
                    d.name.clone()
                };
                for (i, row) in st.sensors.iter().enumerate() {
                    if row.info.device != d.id || skip.contains(&row.info.key) {
                        continue;
                    }
                    let unit = if row.info.unit.is_empty() || row.info.unit == "state" {
                        String::new()
                    } else {
                        format!(" [{}]", row.info.unit)
                    };
                    header.push(field(&format!("{name}: {}{unit}", row.info.label)));
                    cols.push((i, row.info.decimals));
                }
            }
            writeln!(out, "{}", header.join(","))?;
            cols
        };
        out.flush()?;
        let stop = Arc::new(AtomicBool::new(false));
        let rows = Arc::new(AtomicU64::new(0));
        let thread = {
            let (stop, rows) = (stop.clone(), rows.clone());
            std::thread::Builder::new().name("Roch Monitor: CSV log".into()).spawn(move || {
                let mut next = Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    let now = chrono::Local::now();
                    let line = {
                        let st = shared.lock();
                        let mut cells =
                            vec![now.format("%d.%m.%Y").to_string(), now.format("%H:%M:%S%.3f").to_string()];
                        for &(i, decimals) in &columns {
                            cells.push(
                                st.sensors.get(i).map_or(String::new(), |r| format_plain(r.stat.current, decimals)),
                            );
                        }
                        cells.join(",")
                    };
                    if writeln!(out, "{line}").and_then(|_| out.flush()).is_err() {
                        break;
                    }
                    rows.fetch_add(1, Ordering::Relaxed);
                    next = next_row(next, shared.interval(), Instant::now());
                    while !stop.load(Ordering::Relaxed) && Instant::now() < next {
                        std::thread::sleep((next - Instant::now()).min(Duration::from_millis(50)));
                    }
                }
                let _ = out.flush();
            })?
        };
        Ok(CsvLogger { stop, thread: Some(thread), rows, path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rows(&self) -> u64 {
        self.rows.load(Ordering::Relaxed)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for CsvLogger {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_quoted_only_when_needed() {
        assert_eq!(field("CPU: Core Max [°C]"), "CPU: Core Max [°C]");
        assert_eq!(field("A, B"), "\"A, B\"");
        assert_eq!(field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    #[test]
    fn a_stall_costs_one_row_not_a_burst() {
        let t0 = Instant::now();
        let second = Duration::from_secs(1);
        // On time, or a little late: the schedule holds.
        assert_eq!(next_row(t0, second, t0 + Duration::from_millis(20)), t0 + second);
        assert_eq!(next_row(t0, second, t0 + Duration::from_millis(990)), t0 + second);
        // An hour asleep: the next row is now, and the ones after it a second apart from there.
        let woke = t0 + Duration::from_secs(3600);
        assert_eq!(next_row(t0, second, woke), woke);
        assert_eq!(next_row(woke, second, woke + Duration::from_millis(5)), woke + second);
    }
}
