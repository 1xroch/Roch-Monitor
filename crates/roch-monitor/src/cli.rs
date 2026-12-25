//! The command line: one sample of everything, as a table or JSON, or a CSV log for a set time.

use std::io::Write;
use std::time::{Duration, Instant};

use roch_sensors::engine::Engine;
use roch_sensors::hw::Driver;
use roch_sensors::sources::{Options, factories};
use roch_sensors::system::SystemInfo;

use crate::{logger, report};

#[cfg(windows)]
pub const HELP: &str = "\
Roch Monitor — live hardware sensors with current, minimum, maximum and average.

Usage:
  RochMonitor.exe                      open the window (asks for administrator rights)
  RochMonitor.exe --dump [options]     sample for a few seconds and print every sensor
  RochMonitor.exe --log FILE [options] write a CSV log for --seconds, then exit
  RochMonitor.exe --help | --version

Options for --dump and --log:
  --seconds N        how long to sample (default 3 for --dump, 60 for --log)
  --interval MS      polling interval in milliseconds (default 1000, minimum 250)
  --json             --dump prints JSON instead of a table
  --no-hardware      skip the driver-based sources (per-core MSRs, board, DIMMs, MCHBAR, EC)
  --driver NAME      the kernel driver they use: auto (PawnIO where it is installed,
                     inpoutx64 for anything it cannot serve; the default), pawnio or inpoutx64
  --no-gpu           skip the graphics backends
  --no-pmic-adc      read DDR5 PMIC settings but not the ADC (no selector writes)

Window options:
  --no-elevate       run the window without asking for administrator rights
  --settings [PAGE]  open with the Settings window showing, optionally at a page:
                     appearance, colours, text, layout, window or sensors
  --minimized        start in the tray (how Start with Windows launches it)

Per-core temperatures, clocks and VIDs need PawnIO (pawnio.eu). The board, DIMM and
memory-controller sensors use PawnIO too where it is installed, and the inpoutx64 driver
(inpoutx64.dll and inpoutx64.sys beside RochMonitor.exe) where it is not. Both need
administrator rights; everything else works without either.
";

#[cfg(not(windows))]
pub const HELP: &str = "Roch Monitor — read-only hardware monitoring

  rochmonitor                        open the desktop window
  rochmonitor --dump [options]       print a sensor report
  rochmonitor --log FILE [options]   write a CSV log
  rochmonitor --help | --version

Options for --dump and --log:
  --seconds N        duration (default 3 for --dump, 60 for --log)
  --interval MS      polling interval (default 1000, minimum 250)
  --json             print the report as JSON
  --no-hardware      skip CPU power, CPU temperatures, board and DIMM sensors
  --no-gpu           skip graphics sensors
  --board-voltages   read the board's sensors on a Gigabyte Z890 or X870 TACHYON ICE (asks for access)

Window options:
  --settings [PAGE]  open Settings at appearance, colours, text, layout, window or sensors
  --board-voltages   read the board's sensors from the start, and open on the voltages

Setup, run once:
  sudo rochmonitor setup              read the board's sensors and an NVIDIA card's hot spot and memory
                                      chips without a password (a root-owned copy and a polkit rule)
  sudo rochmonitor setup --cpu-power  show CPU package power, which the kernel keeps to root
  rochmonitor setup --status | --show,  sudo rochmonitor setup --undo

Readings come from Linux kernel drivers via /proc and /sys.
";

pub fn wants_command_line(args: &[String]) -> bool {
    args.iter().any(|a| matches!(a.as_str(), "--dump" | "--log" | "--help" | "-h" | "--version" | "/?"))
}

fn value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).map(String::as_str)
}

/// `--log`'s output path: `Err` when `--log` is given with no path or followed by another flag.
fn log_path(args: &[String]) -> Result<Option<&str>, &'static str> {
    let Some(i) = args.iter().position(|a| a == "--log") else {
        return Ok(None);
    };
    match args.get(i + 1).map(String::as_str) {
        Some(path) if !path.is_empty() && !path.starts_with('-') => Ok(Some(path)),
        _ => Err("--log requires a file path (for example: --log sensors.csv)"),
    }
}

/// A whole number after `flag`: `Err` when what follows is not one.
fn number(args: &[String], flag: &str, default: u64) -> Result<u64, String> {
    if !args.iter().any(|a| a == flag) {
        return Ok(default);
    }
    match value(args, flag) {
        Some(v) => v.parse().map_err(|_| format!("{flag} takes a whole number, not {v:?}")),
        None => Err(format!("{flag} takes a whole number")),
    }
}

/// The first argument this command line would otherwise pass over in silence.
fn unknown(args: &[String]) -> Option<&str> {
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--log" | "--seconds" | "--interval" | "--driver" => {
                args.next();
            }
            "--dump" | "--json" | "--no-hardware" | "--no-gpu" | "--no-pmic-adc" | "--no-elevate" | "--elevated" => {}
            "--board-voltages" if cfg!(target_os = "linux") => {}
            other => return Some(other),
        }
    }
    None
}

/// `--driver`'s value: `Err` names a value that is not one.
pub fn driver(args: &[String]) -> Result<Driver, String> {
    match value(args, "--driver") {
        None => Ok(Driver::Auto),
        Some(v) => Driver::parse(v).ok_or_else(|| format!("--driver takes auto, pawnio or inpoutx64, not {v:?}")),
    }
}

/// Whether the board's sensors were asked for by name. Once `setup` has been run they are read anyway.
#[cfg(target_os = "linux")]
pub fn wants_board_voltages(args: &[String]) -> bool {
    args.iter().any(|a| a == "--board-voltages")
}

pub fn options(args: &[String]) -> Options {
    Options {
        hardware: !args.iter().any(|a| a == "--no-hardware"),
        #[cfg(target_os = "linux")]
        board_voltages: wants_board_voltages(args) || roch_sensors::sources::setup::helper_ready(),
        #[cfg(target_os = "linux")]
        board_may_ask: wants_board_voltages(args),
        driver: driver(args).unwrap_or_default(),
        gpu: !args.iter().any(|a| a == "--no-gpu"),
        pmic_adc: !args.iter().any(|a| a == "--no-pmic-adc"),
        ..Options::default()
    }
}

pub fn run(args: &[String]) -> i32 {
    let mut out = std::io::stdout();
    if args.iter().any(|a| matches!(a.as_str(), "--help" | "-h" | "/?")) {
        let _ = write!(out, "{HELP}");
        return 0;
    }
    if args.iter().any(|a| a == "--version") {
        let _ = writeln!(out, "Roch Monitor {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    let logging = match log_path(args) {
        Ok(path) => path,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "{e}");
            return 2;
        }
    };
    let numbers = unknown(args)
        .map_or(Ok(()), |arg| Err(format!("Unknown option {arg:?}; --help lists them")))
        .and_then(|()| number(args, "--seconds", if logging.is_some() { 60 } else { 3 }))
        .and_then(|seconds| Ok((seconds, number(args, "--interval", 1000)?)));
    let (seconds, interval) = match numbers {
        Ok(n) => n,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "{e}");
            return 2;
        }
    };

    match driver(args) {
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "{e}");
            return 2;
        }
        Ok(driver) if !cfg!(windows) && driver != Driver::Auto => {
            let _ = writeln!(
                std::io::stderr(),
                "PawnIO and inpoutx64 are Windows drivers. Linux uses the kernel's sensor interfaces."
            );
            return 2;
        }
        Ok(_) => {}
    }
    let sys = SystemInfo::detect();
    if cfg!(windows) && !sys.elevated && options(args).hardware {
        let _ = writeln!(
            std::io::stderr(),
            "Note: not running as administrator, so neither PawnIO nor inpoutx64 will open; per-core, board, DIMM and MCHBAR sensors will be missing."
        );
    }
    let mut engine = Engine::start(factories(&sys, options(args)), interval, 600);

    if let Some(path) = logging {
        // Let every source declare its rows before the columns are fixed.
        std::thread::sleep(Duration::from_millis(interval.max(1000) + 500));
        let mut log = match logger::CsvLogger::start(engine.shared().clone(), std::path::Path::new(path), &[]) {
            Ok(l) => l,
            Err(e) => {
                let _ = writeln!(std::io::stderr(), "Could not open {path}: {e}");
                return 1;
            }
        };
        let _ = writeln!(out, "Logging to {path} for {seconds} s…");
        let started = Instant::now();
        let duration = Duration::from_secs(seconds);
        while started.elapsed() < duration && log.failure().is_none() {
            std::thread::sleep(Duration::from_millis(200).min(duration - started.elapsed().min(duration)));
        }
        log.stop();
        let _ = writeln!(out, "Wrote {} rows.", log.rows());
        engine.stop();
        if let Some(e) = log.failure() {
            let _ = writeln!(std::io::stderr(), "Logging to {path} stopped early: {e}");
            return 1;
        }
        return 0;
    }

    std::thread::sleep(Duration::from_secs(seconds.max(1)));
    let text = {
        let state = engine.lock();
        if args.iter().any(|a| a == "--json") {
            serde_json::to_string_pretty(&report::json(&state, &sys)).unwrap_or_default()
        } else {
            report::text(&state, &sys)
        }
    };
    engine.stop();
    let _ = writeln!(out, "{text}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn flags_pick_the_front_end() {
        assert!(wants_command_line(&v(&["--dump"])));
        assert!(wants_command_line(&v(&["--log", "a.csv"])));
        assert!(!wants_command_line(&v(&[])));
        assert!(!wants_command_line(&v(&["--no-elevate"])));
    }

    #[test]
    fn options_follow_the_flags() {
        let o = options(&v(&["--dump", "--no-gpu", "--no-pmic-adc"]));
        assert!(o.hardware && !o.gpu && !o.pmic_adc);
        assert_eq!(o.driver, Driver::Auto);
        assert_eq!(options(&v(&["--dump", "--driver", "pawnio"])).driver, Driver::PawnIo);
        assert_eq!(options(&v(&["--driver", "inpoutx64"])).driver, Driver::InpOut);
        assert!(driver(&v(&["--driver", "winring0"])).unwrap_err().contains("winring0"));
    }

    #[test]
    fn a_mistyped_option_is_refused_rather_than_ignored() {
        assert_eq!(unknown(&v(&["--dump", "--json", "--seconds", "2", "--driver", "auto"])), None);
        assert_eq!(unknown(&v(&["--dump", "--jsn"])), Some("--jsn"));
        assert_eq!(unknown(&v(&["--log", "a.csv", "b.csv"])), Some("b.csv"));
        assert_eq!(number(&v(&["--seconds", "7"]), "--seconds", 3), Ok(7));
        assert_eq!(number(&v(&["--dump"]), "--seconds", 3), Ok(3));
        assert!(number(&v(&["--seconds", "-5"]), "--seconds", 3).is_err());
        assert!(number(&v(&["--seconds"]), "--seconds", 3).is_err());
        assert_eq!(run(&v(&["--dump", "--seconds", "soon"])), 2);
        assert_eq!(run(&v(&["--dump", "--interval", "1s"])), 2);
        assert_eq!(run(&v(&["--dump", "--what"])), 2);
    }

    #[test]
    fn log_flag_requires_a_path() {
        assert_eq!(log_path(&v(&["--dump"])), Ok(None));
        assert_eq!(log_path(&v(&["--log", "out.csv"])), Ok(Some("out.csv")));
        assert!(log_path(&v(&["--log"])).is_err());
        assert!(log_path(&v(&["--log", "--seconds", "10"])).is_err());
        assert_eq!(run(&v(&["--log"])), 2);
        assert_eq!(run(&v(&["--log", "--seconds", "10"])), 2);
    }

    #[test]
    fn the_manifest_carries_the_package_version() {
        // The exe's VERSIONINFO follows Cargo.toml by itself; the manifest's identity does not.
        let manifest = include_str!("../assets/app.manifest");
        let wanted = format!("<assemblyIdentity version=\"{}.0\" name=\"RochMonitor\"/>", env!("CARGO_PKG_VERSION"));
        assert!(manifest.contains(&wanted), "bump assets/app.manifest to {wanted}");
    }
}
