//! Optional readings from the ITE Super I/O of the two Gigabyte TACHYON ICE boards, using the maps
//! confirmed on them. The kernel has no driver for these chips.
//! The privileged subprocess publishes fixed-size samples. It accepts no register requests.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, fchown};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;

use crate::engine::{Batch, Factory, Source};
use crate::model::{DeviceInfo, DeviceKind, Group, SensorInfo};
use crate::system::SystemInfo;

use super::{paths, text};

pub const HELPER_ARG: &str = "--board-voltage-helper";
pub const SOURCE_NAME: &str = "Board voltages";
pub const DISMISSED_STATUS: &str = "Administrator authorization was dismissed.";
const VIEWER_ISA_LOCK: &str = ".rochviewer-Global_Access_ISABUS.HTP.Method.lock";

const PRIMARY: Chip = Chip { id: 0x8696, port: 0x2e, base: 0x0a40, name: "IT8696E", step: 0.012 };
const SECONDARY: Chip = Chip { id: 0x8695, port: 0x4e, base: 0x0b10, name: "IT87952E", step: 0.0109 };

struct Chip {
    id: u16,
    port: u16,
    base: u16,
    name: &'static str,
    step: f64,
}

/// A board whose map has been confirmed on the board itself.
struct Board {
    product: &'static str,
    /// Its chips, for the device's detail line.
    chips: &'static str,
    inputs: &'static [Input],
}

#[derive(Clone, Copy)]
enum Kind {
    /// The board's resistor divider ahead of the input, 1.0 for none.
    Volts(f64),
    Celsius,
    /// A tachometer count, whose high byte is in this other register.
    Tach(u8),
}

struct Input {
    /// Its key under the board, the same as the Windows build gives it.
    key: &'static str,
    name: &'static str,
    chip: &'static Chip,
    register: u8,
    kind: Kind,
    range: (f64, f64),
    /// Where the register and divider come from, for the reading's source line.
    basis: &'static str,
}

const fn rail(key: &'static str, name: &'static str, chip: &'static Chip, register: u8, range: (f64, f64)) -> Input {
    Input { key, name, chip, register, kind: Kind::Volts(1.0), range, basis: "Roch Viewer ITE map" }
}

/// A supply rail. The IT8696E's 0x21-0x23 and 0x27/0x28/0x2F inputs and dividers are Gigabyte's
/// usual ITE wiring, the same on both boards. The ATX tolerance band keeps a rail hidden if a board
/// wires that input differently.
const fn supply(key: &'static str, name: &'static str, register: u8, divider: f64, range: (f64, f64)) -> Input {
    Input {
        key,
        name,
        chip: &PRIMARY,
        register,
        kind: Kind::Volts(divider),
        range,
        basis: "Gigabyte ITE supply wiring",
    }
}

const fn thermistor(key: &'static str, name: &'static str, register: u8) -> Input {
    Input {
        key,
        name,
        chip: &PRIMARY,
        register,
        kind: Kind::Celsius,
        range: (1.0, 125.0),
        basis: "Roch Viewer ITE map",
    }
}

/// A fan header. One with nothing on it reads 0xFFFF and stays hidden.
const fn fan(key: &'static str, name: &'static str, low: u8, high: u8) -> Input {
    Input {
        key,
        name,
        chip: &PRIMARY,
        register: low,
        kind: Kind::Tach(high),
        range: (0.0, 25_000.0),
        basis: "Roch Viewer ITE map",
    }
}

const BOARDS: [Board; 2] = [
    Board {
        product: "Z890 AORUS TACHYON ICE",
        chips: "ITE IT8696E + IT87952E",
        inputs: &[
            rail("volt/vcore", "Vcore", &PRIMARY, 0x20, (0.4, 1.8)),
            rail("volt/sa", "VCCSA (System Agent)", &PRIMARY, 0x26, (0.6, 1.7)),
            rail("volt/vnnaon", "CPU VNNAON", &PRIMARY, 0x25, (0.4, 1.4)),
            rail("volt/vdd2", "VDD2 (IMC VDD)", &SECONDARY, 0x21, (0.9, 1.6)),
            rail("volt/vccio", "VCCIO", &SECONDARY, 0x24, (0.8, 1.8)),
            supply("volt/12v", "+12V", 0x22, 6.0, (10.8, 13.2)),
            supply("volt/5v", "+5V", 0x23, 2.5, (4.5, 5.5)),
            supply("volt/3v3", "+3.3V", 0x21, 1.65, (3.0, 3.6)),
            supply("volt/3vsb", "3VSB", 0x27, 2.0, (3.0, 3.6)),
            supply("volt/vbat", "VBAT (CMOS battery)", 0x28, 2.0, (2.0, 3.6)),
            supply("volt/avcc3", "AVCC3", 0x2F, 2.0, (3.0, 3.6)),
        ],
    },
    // The same first chip with AMD's rails on its inputs; `superio::ite_x870_tachyon` says how each
    // was confirmed.
    Board {
        product: "X870 AORUS TACHYON ICE",
        chips: "ITE IT8696E",
        inputs: &[
            thermistor("temp/system", "System 1", 0x29),
            thermistor("temp/pch", "PCH", 0x2A),
            thermistor("temp/cpu", "CPU", 0x2B),
            thermistor("temp/pciex16", "PCIEX16", 0x2C),
            thermistor("temp/vrm", "VRM MOS", 0x2D),
            rail("volt/vcore", "Vcore", &PRIMARY, 0x20, (0.3, 1.8)),
            rail("volt/vcore_soc", "CPU VCORE SoC", &PRIMARY, 0x24, (0.6, 1.5)),
            rail("volt/vcore_misc", "CPU VCORE MISC", &PRIMARY, 0x25, (0.6, 1.5)),
            rail("volt/vddio", "CPU VDDIO_MEM", &PRIMARY, 0x26, (0.9, 1.8)),
            supply("volt/12v", "+12V", 0x22, 6.0, (10.8, 13.2)),
            supply("volt/5v", "+5V", 0x23, 2.5, (4.5, 5.5)),
            supply("volt/3v3", "+3.3V", 0x21, 1.65, (3.0, 3.6)),
            supply("volt/3vsb", "3VSB", 0x27, 2.0, (3.0, 3.6)),
            supply("volt/vbat", "VBAT (CMOS battery)", 0x28, 2.0, (2.0, 3.6)),
            supply("volt/avcc3", "AVCC3", 0x2F, 2.0, (3.0, 3.6)),
            fan("fan/cpu", "CPU Fan", 0x0D, 0x18),
            fan("fan/sys1", "System Fan 1", 0x0E, 0x19),
            fan("fan/sys2", "System Fan 2", 0x0F, 0x1A),
            fan("fan/sys3", "System Fan 3", 0x80, 0x81),
            fan("fan/cpu_opt", "CPU_OPT", 0x82, 0x83),
            fan("fan/fan6", "Fan 6", 0x84, 0x85),
        ],
    },
];

impl Board {
    fn named(product: &str) -> Option<&'static Board> {
        BOARDS.iter().find(|board| product.trim().eq_ignore_ascii_case(board.product))
    }

    /// A sample: its status letter, then each input's low and high byte.
    fn frame(&self, status: u8) -> Vec<u8> {
        let mut frame = vec![0; 1 + 2 * self.inputs.len()];
        frame[0] = status;
        frame
    }
}

pub fn supported(sys: &SystemInfo) -> bool {
    Board::named(&sys.smbios.board_product).is_some()
}

pub fn kernel_owns_superio() -> bool {
    paths("/sys/class/hwmon")
        .iter()
        .any(|path| text(path.join("name")).is_some_and(|name| name.starts_with("it8") || name.starts_with("nct6")))
}

/// `may_ask`: whether starting it may put a password prompt up, in a terminal too.
pub fn factory(sys: &SystemInfo, may_ask: bool) -> (String, Factory) {
    let sys = sys.clone();
    (SOURCE_NAME.to_owned(), Box::new(move |batch| super::boxed(BoardVoltages::start(&sys, may_ask, batch))))
}

/// Where Roch Viewer, run by `uid`, keeps its Super I/O lock: that user's runtime folder, or /tmp
/// where there is none (Roch Viewer's own fallback when XDG_RUNTIME_DIR is unset), as for root
/// under sudo, which has no /run/user/0 unless root logged in. /tmp by name rather than TMPDIR:
/// pkexec clears TMPDIR, so the helper would look somewhere else than a monitor that had it set.
/// A lock someone else made there first fails the owner check in [`open_lock`]: no lock, not theirs.
fn lock_path(uid: u32) -> PathBuf {
    let runtime = Path::new("/run/user").join(uid.to_string());
    let folder = if runtime.is_dir() { runtime } else { PathBuf::from(LOCK_FALLBACK) };
    folder.join(VIEWER_ISA_LOCK)
}

const LOCK_FALLBACK: &str = "/tmp";

/// Whose lock to share: this process's own user, or, running as root, the desktop user pkexec or
/// sudo started it for, whose Roch Viewer runs as them and locks in their folder. Root's own folder
/// would be a lock nobody else takes, and under sudo one that does not exist.
fn desktop_uid() -> u32 {
    // SAFETY: geteuid just returns the current effective UID.
    let euid = unsafe { libc::geteuid() };
    desktop_uid_from(euid, std::env::var("PKEXEC_UID").ok(), std::env::var("SUDO_UID").ok())
}

fn desktop_uid_from(euid: u32, pkexec_uid: Option<String>, sudo_uid: Option<String>) -> u32 {
    if euid != 0 {
        return euid;
    }
    [pkexec_uid, sudo_uid].into_iter().flatten().find_map(|uid| uid.parse().ok()).unwrap_or(0)
}

struct BoardVoltages {
    board: &'static Board,
    device: DeviceInfo,
    child: Option<Child>,
    output: ChildStdout,
    frame: Vec<u8>,
    filled: usize,
    seen: Vec<bool>,
    status: &'static str,
}

impl BoardVoltages {
    fn start(sys: &SystemInfo, may_ask: bool, out: &mut Batch) -> Option<Self> {
        if kernel_owns_superio() {
            out.status("A kernel driver owns the Super I/O. See the kernel sensor readings.");
            return None;
        }
        match Self::launch(sys, may_ask) {
            Ok(source) => Some(source),
            Err(error) => {
                out.status(format!("Could not start the board voltage helper: {error}"));
                None
            }
        }
    }

    fn launch(sys: &SystemInfo, may_ask: bool) -> io::Result<Self> {
        let board = Board::named(&sys.smbios.board_product)
            .ok_or_else(|| io::Error::other("there is no confirmed map for this board"))?;
        // Create the shared lock as the desktop user's (chowned to them when this runs as root
        // under sudo). The helper only opens it and takes a flock.
        open_lock(desktop_uid(), true)?;
        // SAFETY: geteuid just returns the current effective UID.
        let uid = unsafe { libc::geteuid() };
        // The copy `rochmonitor setup` installed, while it is this build: polkit lets that one
        // start without a password.
        let exe = super::setup::helper_program()?;
        let mut command = if uid == 0 {
            Command::new(exe)
        } else {
            let mut command = Command::new("/usr/bin/pkexec");
            command.env_remove("SHELL");
            if !may_ask {
                // Setup's rule is for someone at the machine: over SSH, pkexec would ask in the terminal.
                command.arg("--disable-internal-agent");
            }
            command.arg(exe);
            command
        };
        let mut child = command.arg(HELPER_ARG).stdin(Stdio::inherit()).stdout(Stdio::piped()).spawn()?;
        let output = child.stdout.take().expect("stdout was piped");
        let fd = output.as_raw_fd();
        // SAFETY: fd belongs to output. Only the monitor's read end is made nonblocking.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            board,
            device: DeviceInfo::new("board", DeviceKind::Board, sys.board_name()).detail(board.chips),
            child: Some(child),
            output,
            frame: board.frame(0),
            filled: 0,
            seen: vec![false; board.inputs.len()],
            status: "Waiting for administrator authorization.",
        })
    }

    fn sample(&mut self, out: &mut Batch) {
        self.status = match self.frame[0] {
            b'S' => "Live board sensors from the ITE Super I/O. Hover one for its register.",
            b'B' => "Super I/O bus in use. Waiting for the next sample.",
            b'K' => "A kernel driver took ownership of the Super I/O. Raw readings stopped.",
            b'I' => "The confirmed ITE chips did not answer at their expected ports.",
            b'E' => "The board sensor helper could not access the I/O ports or shared lock.",
            _ => "The board sensor helper sent an invalid sample.",
        };
        let mut any_visible = false;
        for (index, input) in self.board.inputs.iter().enumerate() {
            let raw = [self.frame[1 + 2 * index], self.frame[2 + 2 * index]];
            let value = if self.frame[0] == b'S' { input.decode(raw) } else { None };
            self.seen[index] |= value.is_some();
            if self.seen[index] {
                any_visible = true;
                out.put(&input.info(&self.device.id), value.unwrap_or(f64::NAN));
            }
        }
        if any_visible {
            out.guest_device(self.device.clone());
        }
    }
}

impl Source for BoardVoltages {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn poll(&mut self, out: &mut Batch) {
        let mut latest_frame: Option<Vec<u8>> = None;
        loop {
            match self.output.read(&mut self.frame[self.filled..]) {
                Ok(0) => {
                    if let Some(child) = &mut self.child
                        && let Ok(Some(exit)) = child.try_wait()
                    {
                        match exit.code() {
                            Some(126) => self.status = DISMISSED_STATUS,
                            Some(127) => {
                                self.status = "Administrator authorization is unavailable. Run from a terminal with --board-voltages."
                            }
                            _ if self.status == "Waiting for administrator authorization." => {
                                self.status = "The voltage helper exited before returning readings.";
                            }
                            _ => {}
                        }
                        self.child = None;
                    }
                    break;
                }
                Ok(read) => {
                    self.filled += read;
                    if self.filled == self.frame.len() {
                        // Drain all queued frames and emit only the latest one so intervals > 1 s
                        // do not push multiple readings with identical timestamps.
                        latest_frame = Some(self.frame.clone());
                        self.filled = 0;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    self.status = "Lost connection to the board voltage helper.";
                    break;
                }
            }
        }
        if let Some(frame) = latest_frame {
            self.frame = frame;
            self.sample(out);
        }
        out.status(self.status);
    }

    fn is_finished(&self) -> bool {
        self.child.is_none()
    }
}

impl Drop for BoardVoltages {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Closing stdout makes the elevated helper stop on its next write. Don't interrupt
            // it during a register transaction. Cancel pkexec only while authorization is pending.
            if !crate::hw::is_elevated() && self.status == "Waiting for administrator authorization." {
                let _ = child.kill();
            }
            let _ =
                std::thread::Builder::new().name("Roch Monitor: reap board voltage helper".into()).spawn(move || {
                    let _ = child.wait();
                });
        }
    }
}

/// ITE's 1.35 MHz tachometer clock over two pulses a revolution, on a 16-bit count.
const TACH_CLOCK: f64 = 1_350_000.0;

impl Input {
    fn decode(&self, raw: [u8; 2]) -> Option<f64> {
        let value = match self.kind {
            Kind::Volts(divider) => f64::from(raw[0]) * self.chip.step * divider,
            Kind::Celsius => f64::from(raw[0]),
            Kind::Tach(_) => match u16::from_le_bytes(raw) {
                // Stopped, or nothing on the header: too slow to count reads all ones.
                0 | u16::MAX => return None,
                count => (TACH_CLOCK / (2.0 * f64::from(count))).round(),
            },
        };
        (self.range.0..=self.range.1).contains(&value).then_some(value)
    }

    fn info(&self, device: &str) -> SensorInfo {
        let (group, unit, decimals, how) = match self.kind {
            Kind::Volts(1.0) => (Group::Voltages, "V", 3, String::new()),
            Kind::Volts(divider) => (Group::Voltages, "V", 3, format!(" ×{divider}")),
            Kind::Celsius => (Group::Temperatures, "°C", 1, String::new()),
            Kind::Tach(high) => (Group::Fans, "RPM", 0, format!("/0x{high:02X}")),
        };
        SensorInfo::new(device, self.key, group, self.name, unit, decimals)
            .source(format!("{} 0x{:02X}{how} · {}", self.chip.name, self.register, self.basis))
    }
}

fn open_lock(uid: u32, create: bool) -> io::Result<File> {
    let path = lock_path(uid);
    let open = |new: bool| {
        let mut options = OpenOptions::new();
        options.read(true).write(create).mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        if new {
            options.create_new(true);
        }
        options.open(&path)
    };
    let file = if create {
        match open(true) {
            Ok(file) => {
                // Made here, so it is ours to give: root under sudo makes it for the desktop user,
                // whose Roch Viewer must be able to open it. Nothing that was already there is
                // chowned.
                // SAFETY: geteuid just returns the current effective UID.
                if unsafe { libc::geteuid() } != uid {
                    fchown(&file, Some(uid), None)?;
                }
                file
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => open(false)?,
            Err(error) => return Err(error),
        }
    } else {
        open(false)?
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != uid {
        return Err(io::Error::other("Invalid Roch Viewer ISA lock file"));
    }
    Ok(file)
}

fn write_port(io: &File, port: u16, byte: u8) -> io::Result<()> {
    io.write_all_at(&[byte], u64::from(port))
}

fn read_register(io: &File, port: u16, register: u8) -> io::Result<u8> {
    write_port(io, port, register)?;
    let mut value = [0];
    io.read_exact_at(&mut value, u64::from(port + 1))?;
    Ok(value[0])
}

impl Chip {
    fn matches(&self, io: &File) -> io::Result<bool> {
        let port = self.port;
        let result = (|| {
            for value in [0x87, 0x01, 0x55, if port == 0x2e { 0x55 } else { 0xaa }] {
                write_port(io, port, value)?;
            }
            let id = u16::from_be_bytes([read_register(io, port, 0x20)?, read_register(io, port, 0x21)?]);
            if id != self.id {
                return Ok(false);
            }
            write_port(io, port, 0x07)?;
            write_port(io, port + 1, 0x04)?;
            let base = u16::from_be_bytes([read_register(io, port, 0x60)?, read_register(io, port, 0x61)?]);
            Ok(base == self.base)
        })();
        let exit = write_port(io, port, 0x02).and_then(|()| write_port(io, port + 1, 0x02));
        result.and_then(|present| exit.map(|()| present))
    }
}

fn publish(board: &Board, io: &File, lock: &File, out: &mut impl Write) -> io::Result<()> {
    let mut identified = None;
    loop {
        let mut frame = board.frame(0);
        if kernel_owns_superio() {
            frame[0] = b'K';
        } else if lock.try_lock().is_ok() {
            let sample = (|| -> io::Result<()> {
                let (primary, secondary) = match identified {
                    Some(chips) => chips,
                    None => {
                        // The second chip is only looked for on a board that has one.
                        let second = board.inputs.iter().any(|input| input.chip.id == SECONDARY.id);
                        let chips = (PRIMARY.matches(io)?, second && SECONDARY.matches(io)?);
                        identified = Some(chips);
                        chips
                    }
                };
                frame[0] = if primary || secondary { b'S' } else { b'I' };
                for (index, input) in board.inputs.iter().enumerate() {
                    let present = if input.chip.id == PRIMARY.id { primary } else { secondary };
                    if present {
                        let port = input.chip.base + 5;
                        frame[1 + 2 * index] = read_register(io, port, input.register)?;
                        if let Kind::Tach(high) = input.kind {
                            frame[2 + 2 * index] = read_register(io, port, high)?;
                        }
                    }
                }
                Ok(())
            })();
            let _ = lock.unlock();
            if sample.is_err() {
                frame[0] = b'E';
            }
        } else {
            frame[0] = b'B';
        }
        out.write_all(&frame)?;
        out.flush()?;
        if !matches!(frame[0], b'S' | b'B') {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Entry point for the isolated, board-specific collector. All selectors and ports are constants.
pub fn serve() -> i32 {
    if !crate::hw::is_elevated() {
        return 1;
    }
    let Some(board) = text("/sys/class/dmi/id/board_name").as_deref().and_then(Board::named) else {
        return 1;
    };
    let uid = desktop_uid();
    let mut stdout = io::stdout().lock();
    if kernel_owns_superio() {
        let _ = stdout.write_all(&board.frame(b'K'));
        return 0;
    }
    let result = open_lock(uid, false)
        .and_then(|lock| OpenOptions::new().read(true).write(true).open("/dev/port").map(|io| (lock, io)));
    match result {
        Ok((lock, io)) => {
            let _ = publish(board, &io, &lock, &mut stdout);
            0
        }
        Err(_) => {
            let _ = stdout.write_all(&board.frame(b'E'));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(board: &str, key: &str) -> &'static Input {
        Board::named(board).unwrap().inputs.iter().find(|input| input.key == key).unwrap()
    }

    #[test]
    fn the_two_ite_chips_use_their_validated_voltage_steps() {
        let z890 = |key, raw| input("Z890 AORUS TACHYON ICE", key).decode([raw, 0]).unwrap();
        assert!((z890("volt/sa", 109) - 1.308).abs() < 1e-9);
        assert!((z890("volt/vdd2", 101) - 1.1009).abs() < 1e-9);
        assert!((z890("volt/12v", 168) - 12.096).abs() < 1e-9);
        for input in BOARDS.iter().flat_map(|board| board.inputs) {
            assert_eq!(input.decode([0, 0]), None, "{}", input.name);
            assert_eq!(input.decode([255, 255]), None, "{}", input.name);
        }
    }

    #[test]
    fn the_x870_board_decodes_to_what_hwinfo_showed_for_the_same_counts() {
        let x870 = |key, raw| input(" x870 aorus tachyon ice ", key).decode(raw).unwrap();
        for (key, raw, shown) in [
            ("volt/12v", 168, 12.096),
            ("volt/vcore_soc", 106, 1.272),
            ("volt/vcore_misc", 93, 1.116),
            ("volt/vddio", 119, 1.428),
            ("temp/pciex16", 34, 34.0),
        ] {
            assert!((x870(key, [raw, 0]) - shown).abs() < 1e-9, "{key}");
        }
        assert_eq!(x870("fan/cpu_opt", 187u16.to_le_bytes()), 3610.0);
        assert_eq!(x870("fan/cpu", 433u16.to_le_bytes()), 1559.0);
        assert!(Board::named("X870E AORUS MASTER").is_none(), "a map is only its own board's");
    }

    #[test]
    fn a_board_names_each_reading_once() {
        for board in &BOARDS {
            let keys: std::collections::BTreeSet<_> = board.inputs.iter().map(|input| input.key).collect();
            assert_eq!(keys.len(), board.inputs.len(), "{}", board.product);
            assert_eq!(board.frame(b'S').len(), 1 + 2 * board.inputs.len());
        }
    }

    #[test]
    fn root_shares_the_desktop_user_s_lock() {
        // As a user: that user's, whatever the environment says.
        assert_eq!(desktop_uid_from(1000, Some("0".into()), Some("1001".into())), 1000);
        // As root through pkexec (the helper) or sudo (the whole monitor): the user behind it.
        assert_eq!(desktop_uid_from(0, Some("1000".into()), None), 1000);
        assert_eq!(desktop_uid_from(0, None, Some("1000".into())), 1000);
        assert_eq!(desktop_uid_from(0, Some("x".into()), Some("1000".into())), 1000);
        // Root logged in as root: its own.
        assert_eq!(desktop_uid_from(0, None, None), 0);
    }

    #[test]
    fn a_user_without_a_runtime_folder_locks_where_roch_viewer_falls_back_to() {
        // No such user has a /run/user folder. /tmp whatever TMPDIR says, which pkexec clears.
        assert_eq!(lock_path(4_000_000_000), Path::new("/tmp").join(VIEWER_ISA_LOCK));
    }
}
