//! CSV logging, the way HWiNFO logs: one row per interval, one column per sensor, the columns fixed
//! when logging starts so a spreadsheet can read the whole file.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use roch_sensors::engine::Shared;

pub struct CsvLogger {
    stop_signal: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
    rows: Arc<AtomicU64>,
    /// Why the log ended by itself: a full disk, a drive that went away.
    failure: Arc<Mutex<Option<String>>>,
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

fn create_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    Ok(())
}

impl CsvLogger {
    /// Start writing to `path`. `skip` are sensor keys left out (the ones hidden in the window).
    pub fn start(shared: Arc<Shared>, path: &Path, skip: &[String]) -> std::io::Result<CsvLogger> {
        create_parent_dir(path)?;
        Self::start_into(File::create(path)?, shared, path, skip)
    }

    fn start_into(
        file: impl Write + Send + 'static,
        shared: Arc<Shared>,
        path: &Path,
        skip: &[String],
    ) -> std::io::Result<CsvLogger> {
        let mut out = BufWriter::new(file);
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
        let stop_signal = Arc::new((Mutex::new(false), Condvar::new()));
        let rows = Arc::new(AtomicU64::new(0));
        let failure = Arc::new(Mutex::new(None));
        let thread = {
            let (stop_signal, rows, failure) = (stop_signal.clone(), rows.clone(), failure.clone());
            std::thread::Builder::new().name("Roch Monitor: CSV log".into()).spawn(move || {
                let mut next = Instant::now();
                let mut line = String::with_capacity(columns.len() * 10 + 32);
                let (lock, cvar) = &*stop_signal;
                loop {
                    if *lock.lock().unwrap_or_else(|e| e.into_inner()) {
                        break;
                    }
                    let now = chrono::Local::now();
                    line.clear();
                    let _ = write!(line, "{},{}", now.format("%d.%m.%Y"), now.format("%H:%M:%S%.3f"));
                    {
                        let st = shared.lock();
                        for &(i, decimals) in &columns {
                            line.push(',');
                            if let Some(r) = st.sensors.get(i)
                                && r.stat.current.is_finite()
                            {
                                let _ = write!(line, "{:.*}", decimals as usize, r.stat.current);
                            }
                        }
                    }
                    if let Err(e) = writeln!(out, "{line}").and_then(|_| out.flush()) {
                        *failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
                        break;
                    }
                    rows.fetch_add(1, Ordering::Relaxed);
                    next = next_row(next, shared.interval(), Instant::now());
                    let mut stopping = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while !*stopping {
                        let now = Instant::now();
                        if now >= next {
                            break;
                        }
                        let (guard, _) = cvar.wait_timeout(stopping, next - now).unwrap_or_else(|e| e.into_inner());
                        stopping = guard;
                    }
                    if *stopping {
                        break;
                    }
                }
                let _ = out.flush();
            })?
        };
        Ok(CsvLogger { stop_signal, thread: Some(thread), rows, failure, path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rows(&self) -> u64 {
        self.rows.load(Ordering::Relaxed)
    }

    /// Set once a row could not be written; nothing more is.
    pub fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn stop(&mut self) {
        let (lock, cvar) = &*self.stop_signal;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cvar.notify_all();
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

    /// A disk with room for so many writes.
    struct Disk(usize);

    impl Write for Disk {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                return Err(std::io::Error::other("no space left"));
            }
            self.0 -= 1;
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_log_that_can_no_longer_be_written_says_so() {
        let mut engine = roch_sensors::engine::Engine::start(Vec::new(), 250, 2);
        let start = |room| CsvLogger::start_into(Disk(room), engine.shared().clone(), Path::new("full.csv"), &[]);
        assert!(start(0).is_err(), "no room for the header");

        // The header and one row fit; the second row does not.
        let mut log = start(2).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while log.failure().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(log.failure().as_deref(), Some("no space left"));
        log.stop();
        assert_eq!(log.rows(), 1);
        engine.stop();
    }

    #[test]
    fn bare_filename_does_not_fail_parent_directory_creation() {
        assert!(create_parent_dir(Path::new("out.csv")).is_ok());
    }
}
