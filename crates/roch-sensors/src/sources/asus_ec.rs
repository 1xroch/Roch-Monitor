//! The ACPI embedded controller, for the board sensors nothing else carries (Roch Viewer's
//! `asus_ec`). On the ASUS Z790 bench the VRM temperature lives here and nowhere on the Super I/O.
//!
//! The EC protocol is the ACPI standard; what is in its RAM is the board maker's, and differs from
//! one model to the next, so the map is gated on the model it was confirmed on. Roch Viewer gates
//! on the vendor alone, but another ASUS board's byte at the same address would decode to a
//! plausible temperature rather than an error, which is the failure the gate exists for. And the
//! EC is not this program's alone: Windows' ACPI driver talks to it through the same two ports,
//! under the ACPI Global Lock, which nothing in user mode can take. A transaction of ours landing
//! inside one of its own can hand the EC the wrong byte, so the ports are touched only where what
//! comes back is known to be worth it.
//!
//! Through PawnIO's LpcACPIEC module where it is installed, which admits ports 0x62 and 0x66 and
//! nothing else; through inpoutx64 otherwise.
//!
//! SAFETY: only RD_EC (0x80) is defined here. There is no WR_EC constant, no data-write primitive
//! and no path that could assemble one: on many boards the EC owns fan control and charging. The
//! writes that do happen are the read protocol itself (the command byte and the register
//! address). Every wait is bounded, and the EC mutex is held for each transaction.

use std::time::{Duration, Instant};

use crate::engine::{Batch, Source};
use crate::hw::Driver;
use crate::hw::inpout::driver;
use crate::hw::mutex;
use crate::hw::ports::Ports;
use crate::model::{Group, SensorInfo};
use crate::sources::superio::board_device;
use crate::system::SystemInfo;

const DATA: u16 = 0x62;
const COMMAND: u16 = 0x66;
const OUTPUT_FULL: u8 = 1 << 0;
const INPUT_FULL: u8 = 1 << 1;
const RD_EC: u8 = 0x80;
const TIMEOUT: Duration = Duration::from_millis(20);

/// Confirmed on ASUS ROG MAXIMUS Z790 APEX against HWiNFO's own "ASUS EC" section and through a
/// load cycle: 40 °C idle, 43 loaded, 40 recovered. Four other registers swing 33 -> 65 °C across
/// the same cycle, a die sensor mirrored; a VRM has far more thermal mass and moves a few degrees.
const VRM: u8 = 0x33;

/// SMBIOS board products the map was confirmed on, compared whole, ignoring case.
const CONFIRMED_BOARDS: [&str; 1] = ["ROG MAXIMUS Z790 APEX"];

/// Whether this machine is an ASUS board the EC map was confirmed on.
pub fn confirmed_board(sys: &SystemInfo) -> bool {
    let product = sys.smbios.board_product.trim();
    sys.is_asus() && CONFIRMED_BOARDS.iter().any(|b| b.eq_ignore_ascii_case(product))
}

pub struct AsusEc {
    io: Ports,
    sys: SystemInfo,
}

impl AsusEc {
    pub fn detect(sys: &SystemInfo, out: &mut Batch, driver_choice: Driver) -> Option<AsusEc> {
        if !sys.is_asus() {
            out.status(format!(
                "ASUS EC: not read; this board is {}'s, and the EC register map is ASUS's.",
                sys.board_maker()
            ));
            return None;
        }
        if !confirmed_board(sys) {
            out.status(format!(
                "ASUS EC: not read on the {}; its VRM register was confirmed on the {} only, and an EC read shares the controller with Windows' ACPI driver.",
                sys.board_name(),
                CONFIRMED_BOARDS.join(", ")
            ));
            return None;
        }
        let mut reasons = Vec::new();
        #[cfg(windows)]
        if driver_choice.pawnio() {
            match crate::hw::pawnio::PortModule::acpi_ec() {
                Ok(m) => return Some(AsusEc { io: Ports::PawnIo(m), sys: sys.clone() }),
                Err(e) => reasons.push(e),
            }
        }
        if driver_choice.inpout() {
            match driver() {
                Ok(io) => return Some(AsusEc { io: Ports::InpOut(io), sys: sys.clone() }),
                Err(e) => reasons.push(e.to_owned()),
            }
        }
        out.status(format!("ASUS EC unavailable: {}.", reasons.join("; ")));
        None
    }

    fn wait(&self, bit: u8, set: bool) -> Option<()> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if (self.io.inb(COMMAND)? & bit != 0) == set {
                return Some(());
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_micros(100));
        }
    }

    fn read(&self, register: u8) -> Option<u8> {
        let _ec = mutex::ec().lock(mutex::WAIT_MS)?;
        // A byte another owner left in the output buffer would come back as ours.
        if self.io.inb(COMMAND)? & OUTPUT_FULL != 0 {
            self.io.inb(DATA)?;
        }
        self.wait(INPUT_FULL, false)?;
        self.io.outb(COMMAND, RD_EC)?;
        self.wait(INPUT_FULL, false)?;
        self.io.outb(DATA, register)?;
        self.wait(OUTPUT_FULL, true)?;
        self.io.inb(DATA)
    }
}

impl Source for AsusEc {
    fn name(&self) -> &str {
        "ASUS EC"
    }

    fn poll(&mut self, out: &mut Batch) {
        out.guest_device(board_device(&self.sys, "ASUS EC"));
        out.status(format!("ASUS EC: VRM temperature at EC register 0x33, through {}.", self.io.driver()));
        let vrm = self.read(VRM).map(|raw| raw as i8 as f64).filter(|t| (-20.0..=125.0).contains(t));
        out.put(
            &SensorInfo::new("board", "temp/vrm-ec", Group::Temperatures, "VRM (EC)", "°C", 1)
                .source("ASUS EC register 0x33"),
            vrm.unwrap_or(f64::NAN),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::smbios::Smbios;

    fn system(maker: &str, product: &str) -> SystemInfo {
        SystemInfo {
            smbios: Smbios { board_manufacturer: maker.into(), board_product: product.into(), ..Default::default() },
            ..Default::default()
        }
    }

    #[test]
    fn only_the_board_the_map_was_confirmed_on_is_read() {
        assert!(confirmed_board(&system("ASUSTeK COMPUTER INC.", "ROG MAXIMUS Z790 APEX")));
        assert!(confirmed_board(&system("ASUSTeK COMPUTER INC.", "rog maximus z790 apex ")));
        // Another ASUS board, even a close relative, has its own EC firmware.
        assert!(!confirmed_board(&system("ASUSTeK COMPUTER INC.", "ROG MAXIMUS Z790 APEX ENCORE")));
        assert!(!confirmed_board(&system("ASUSTeK COMPUTER INC.", "ROG CROSSHAIR X870E HERO")));
        // The name alone is not enough: the vendor has to be ASUS too.
        assert!(!confirmed_board(&system("Gigabyte Technology Co., Ltd.", "ROG MAXIMUS Z790 APEX")));
    }
}
