//! An NVIDIA card's hot spot and memory chip temperatures on Linux.
//!
//! The driver answers every other reading for any user, but these are read from the card's registers,
//! which it does only for root. So once `rochmonitor setup` has been run, a helper (this same program,
//! started through `pkexec`) reads them. It answers for the temperature registers alone, and it is never
//! started where it would put a password prompt up.
//!
//! A request is the card's PCI bus, a count and that many register offsets, each a little-endian `u32`.
//! The answer is a count, then a byte (1 = read) and a `u32` for each; a count of 0 is a refusal.

use std::io::{self, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

use roch_core::GpuBackend;
use roch_nvidia::{NvidiaBackend, private};

pub const HELPER_ARG: &str = "--gpu-temperature-helper";

/// The helper's first byte, once it has the driver open.
const READY: u8 = b'R';
/// More than one card has temperature registers, and one driver call's worth.
const MAX_REGISTERS: usize = 256;

fn read_word(from: &mut impl Read) -> io::Result<u32> {
    let mut word = [0; 4];
    from.read_exact(&mut word)?;
    Ok(u32::from_le_bytes(word))
}

/// A running helper.
struct Link {
    child: Child,
    /// `None` only while dropping.
    input: Option<ChildStdin>,
    output: ChildStdout,
}

impl Drop for Link {
    fn drop(&mut self) {
        // The end of its input is the helper's cue to leave; then it is reaped.
        drop(self.input.take());
        let _ = self.child.wait();
    }
}

impl Link {
    fn start(mut command: Command) -> io::Result<Link> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let input = child.stdin.take();
        let output = child.stdout.take().expect("stdout was piped");
        let mut link = Link { child, input, output };
        let mut ready = [0];
        link.output.read_exact(&mut ready)?;
        if ready == [READY] { Ok(link) } else { Err(io::ErrorKind::InvalidData.into()) }
    }

    fn ask(&mut self, bus: u32, offsets: &[u32]) -> io::Result<Option<Vec<Option<u32>>>> {
        let input = self.input.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        let request: Vec<u8> =
            [bus, offsets.len() as u32].iter().chain(offsets).flat_map(|word| word.to_le_bytes()).collect();
        input.write_all(&request)?;
        match read_word(&mut self.output)? as usize {
            0 => Ok(None),
            count if count == offsets.len() => {
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    let mut read = [0];
                    self.output.read_exact(&mut read)?;
                    let value = read_word(&mut self.output)?;
                    values.push((read[0] == 1).then_some(value));
                }
                Ok(Some(values))
            }
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

/// `pkexec` with nothing of its own to ask with: setup's rule lets this through or it fails.
fn helper_command() -> io::Result<Command> {
    let mut command = Command::new("/usr/bin/pkexec");
    // pkexec refuses to run at all when SHELL is not one of /etc/shells, and has no use for it.
    command.env_remove("SHELL").arg("--disable-internal-agent").arg(super::setup::helper_program()?).arg(HELPER_ARG);
    Ok(command)
}

/// Whether the registers can be read here: as root, or through a helper that starts without a prompt.
pub fn available() -> bool {
    crate::hw::is_elevated() || super::setup::helper_ready()
}

/// Start the helper, unless this is root and needs none or it would ask for a password, and have the
/// NVIDIA backend read those registers through it. Off this thread: the card's other readings do not
/// wait for it, and the temperatures join them once it answers.
pub fn attach() {
    if crate::hw::is_elevated() || !super::setup::helper_ready() {
        return;
    }
    let start = || {
        let Ok(link) = helper_command().and_then(Link::start) else { return };
        let link = Mutex::new(Some(link));
        private::set_register_reader(Some(Arc::new(move |bus, offsets| {
            let mut link = link.lock().unwrap_or_else(|e| e.into_inner());
            match link.as_mut()?.ask(bus, offsets) {
                Ok(values) => values,
                // Nothing after this can be trusted to be in step.
                Err(_) => {
                    *link = None;
                    None
                }
            }
        })));
    };
    let _ = std::thread::Builder::new().name("Roch Monitor: GPU temperature helper".into()).spawn(start);
}

/// Answer requests until the monitor closes its end.
fn answer(
    from: &mut impl Read,
    to: &mut impl Write,
    mut read: impl FnMut(u32, &[u32]) -> Option<Vec<Option<u32>>>,
) -> io::Result<()> {
    to.write_all(&[READY])?;
    to.flush()?;
    loop {
        let bus = read_word(from)?;
        let count = read_word(from)? as usize;
        if count == 0 || count > MAX_REGISTERS {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let offsets = (0..count).map(|_| read_word(from)).collect::<io::Result<Vec<u32>>>()?;
        let allowed = offsets.iter().all(|&offset| private::is_temperature_register(offset));
        let values = if allowed { read(bus, &offsets) } else { None };
        let mut reply = Vec::with_capacity(4 + 5 * count);
        match values.filter(|values| values.len() == count) {
            Some(values) => {
                reply.extend((count as u32).to_le_bytes());
                for value in values {
                    reply.push(u8::from(value.is_some()));
                    reply.extend(value.unwrap_or(0).to_le_bytes());
                }
            }
            None => reply.extend(0u32.to_le_bytes()),
        }
        to.write_all(&reply)?;
        to.flush()?;
    }
}

/// Entry point of the helper.
pub fn serve() -> i32 {
    if !crate::hw::is_elevated() {
        return 1;
    }
    let mut backend = NvidiaBackend::new();
    if backend.initialize().is_err() {
        return 1;
    }
    let _ = answer(&mut io::stdin().lock(), &mut io::stdout().lock(), |bus, offsets| {
        let gpu = backend.devices().iter().find(|device| device.pci_bus == Some(bus))?.index;
        backend.read_registers(gpu, offsets).ok()
    });
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first offset the helper answers for.
    fn temperature_register() -> u32 {
        (0..0x0200_0000).step_by(4).find(|&offset| private::is_temperature_register(offset)).unwrap()
    }

    fn request(bus: u32, offsets: &[u32]) -> Vec<u8> {
        [bus, offsets.len() as u32].iter().chain(offsets).flat_map(|word| word.to_le_bytes()).collect()
    }

    #[test]
    fn only_temperature_registers_are_read() {
        let register = temperature_register();
        let mut asked = Vec::new();
        let mut reply = Vec::new();
        let requests = [request(1, &[register]), request(1, &[register, 0]), request(1, &[register])].concat();
        let end = answer(&mut requests.as_slice(), &mut reply, |bus, offsets| {
            asked.push((bus, offsets.to_vec()));
            Some(vec![Some(7)])
        });
        assert_eq!(end.unwrap_err().kind(), io::ErrorKind::UnexpectedEof, "it leaves when the monitor does");
        assert_eq!(asked, [(1, vec![register]), (1, vec![register])], "a request with any other register is not read");
        let one = [1, 0, 0, 0, 1, 7, 0, 0, 0];
        assert_eq!(reply, [&[READY][..], &one, &[0, 0, 0, 0], &one].concat());
    }

    #[test]
    fn a_request_too_long_to_be_real_ends_the_helper() {
        let mut reply = Vec::new();
        let long: Vec<u8> = [1u32, u32::MAX].iter().flat_map(|word| word.to_le_bytes()).collect();
        let end = answer(&mut long.as_slice(), &mut reply, |_, _| panic!("nothing to read"));
        assert_eq!(end.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn the_monitor_reads_the_helper_s_answers() {
        // A stand-in helper: ready, one register read, one refused, then a refusal of the whole request.
        let script = "printf 'R\\002\\000\\000\\000\\001\\007\\000\\000\\000\\000\\000\\000\\000\\000\\000\\000\\000\\000'; cat >/dev/null";
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let mut link = Link::start(command).unwrap();
        assert_eq!(link.ask(1, &[4, 8]).unwrap(), Some(vec![Some(7), None]));
        assert_eq!(link.ask(1, &[4, 8]).unwrap(), None);

        let mut refused = Command::new("sh");
        refused.args(["-c", "exit 126"]);
        assert!(Link::start(refused).is_err());
    }
}
