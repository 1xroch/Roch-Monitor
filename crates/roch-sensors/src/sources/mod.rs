//! Every sensor source, and the list the engine starts from.

#[cfg(not(target_os = "linux"))]
pub mod amd_smu;
#[cfg(not(target_os = "linux"))]
pub mod asus_ec;
#[cfg(not(target_os = "linux"))]
pub mod cpu_load;
#[cfg(not(target_os = "linux"))]
pub mod dimm;
#[cfg(not(target_os = "linux"))]
pub mod drives;
pub mod gpu;
#[cfg(not(target_os = "linux"))]
pub mod intel_mchbar;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(target_os = "linux"))]
pub mod msr;
#[cfg(not(target_os = "linux"))]
pub mod network;
#[cfg(not(target_os = "linux"))]
pub mod smbus;
#[cfg(not(target_os = "linux"))]
pub mod superio;
pub mod system_usage;
#[cfg(not(target_os = "linux"))]
pub mod whea;

#[cfg(not(target_os = "linux"))]
use std::sync::Arc;

use crate::engine::Source;
#[cfg(not(target_os = "linux"))]
use crate::engine::{Batch, Factory};
#[cfg(not(target_os = "linux"))]
use crate::system::SystemInfo;

/// Which optional sources to start.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    /// The driver-based transports: the per-core MSRs, the board, DIMM, MCHBAR and EC sensors,
    /// and the AMD SMU's PM table.
    pub hardware: bool,
    #[cfg(target_os = "linux")]
    pub board_voltages: bool,
    /// Whether starting the board's helper may ask for a password: it was asked for by name.
    #[cfg(target_os = "linux")]
    pub board_may_ask: bool,
    /// Which kernel driver those go through.
    pub driver: crate::hw::Driver,
    pub gpu: bool,
    pub drives: bool,
    pub network: bool,
    /// Read the DDR5 PMIC's ADC (one selector write per channel, restored afterwards). Off reads
    /// only what needs no write: the hub temperature and the VID settings.
    pub pmic_adc: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            hardware: true,
            #[cfg(target_os = "linux")]
            board_voltages: false,
            #[cfg(target_os = "linux")]
            board_may_ask: false,
            driver: crate::hw::Driver::Auto,
            gpu: true,
            drives: true,
            network: true,
            pmic_adc: true,
        }
    }
}

fn boxed<S: Source + 'static>(s: Option<S>) -> Option<Box<dyn Source>> {
    s.map(|s| Box::new(s) as Box<dyn Source>)
}

#[cfg(not(target_os = "linux"))]
struct MsrSignal(Arc<(std::sync::Mutex<Option<bool>>, std::sync::Condvar)>);

#[cfg(not(target_os = "linux"))]
struct MsrPending {
    signal: MsrSignal,
    settled: bool,
}

#[cfg(not(target_os = "linux"))]
impl MsrSignal {
    fn new() -> Self {
        Self(Arc::new((std::sync::Mutex::new(None), std::sync::Condvar::new())))
    }

    fn clone_handle(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    fn pending(&self) -> MsrPending {
        MsrPending { signal: self.clone_handle(), settled: false }
    }

    fn settle(&self, available: bool) {
        let (lock, cv) = &*self.0;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(available);
        cv.notify_all();
    }

    fn wait(&self, timeout: std::time::Duration) -> bool {
        let (lock, cv) = &*self.0;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = std::time::Instant::now() + timeout;
        while guard.is_none() {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return false;
            }
            let (g, _) = cv.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
        guard.unwrap_or(false)
    }
}

#[cfg(not(target_os = "linux"))]
impl MsrPending {
    fn settle(mut self, available: bool) {
        self.settled = true;
        self.signal.settle(available);
    }
}

#[cfg(not(target_os = "linux"))]
impl Drop for MsrPending {
    fn drop(&mut self) {
        if !self.settled {
            self.signal.settle(false);
        }
    }
}

/// The sources for this machine, each as a factory the engine runs on the source's own thread.
#[cfg(not(target_os = "linux"))]
pub fn factories(sys: &SystemInfo, options: Options) -> Vec<(String, Factory)> {
    let sys = Arc::new(sys.clone());
    let mut list: Vec<(String, Factory)> = Vec::new();
    let mut add = |name: &str, f: Factory| list.push((name.to_owned(), f));

    {
        let s = sys.clone();
        add("System", Box::new(move |_: &mut Batch| boxed(Some(system_usage::SystemUsage::new(&s)))));
    }
    // Let the "Per-core MSRs" thread open PawnIO once and signal "CPU counters" rather than
    // loading and verifying IntelMSR.bin synchronously on the UI thread before the engine starts.
    let driver = options.driver;
    let msr_signal = MsrSignal::new();
    let smu_clocks = amd_smu::CoreClocksSignal::new();
    if !options.hardware {
        msr_signal.settle(false);
        smu_clocks.pending().settle(false);
    } else if !driver.pawnio() {
        msr_signal.settle(false);
    }
    {
        let s = sys.clone();
        let signal = smu_clocks.clone();
        let msr_wait = msr_signal.clone_handle();
        add(
            "CPU counters",
            Box::new(move |b: &mut Batch| {
                let msr = msr_wait.wait(std::time::Duration::from_secs(2));
                boxed(cpu_load::CpuLoad::detect(&s, b, msr, signal))
            }),
        );
    }
    if options.hardware {
        let s = sys.clone();
        if driver.pawnio() {
            let pending_msr = msr_signal.pending();
            add(
                "Per-core MSRs",
                Box::new(move |b: &mut Batch| {
                    let detected = msr::CpuMsr::detect(&s, b);
                    pending_msr.settle(detected.is_some());
                    boxed(detected)
                }),
            );
        } else {
            add(
                "Per-core MSRs",
                Box::new(|b: &mut Batch| {
                    b.status("Per-core MSRs: read through PawnIO only, which --driver inpoutx64 rules out.");
                    None
                }),
            );
        }
        let s = sys.clone();
        add("MCHBAR", Box::new(move |b: &mut Batch| boxed(intel_mchbar::IntelMchbar::detect(&s, b, driver))));
        let s = sys.clone();
        let pending = smu_clocks.pending();
        add(
            "SMU PM table",
            Box::new(move |b: &mut Batch| {
                // Answers "no core clocks" by itself if detect panics.
                let smu = amd_smu::AmdSmu::detect(&s, b, driver);
                pending.settle(smu.as_ref().is_some_and(amd_smu::AmdSmu::has_core_clocks));
                boxed(smu)
            }),
        );
        let s = sys.clone();
        add("Super I/O", Box::new(move |b: &mut Batch| boxed(superio::SuperIo::detect(&s, b, driver))));
        let s = sys.clone();
        add("ASUS EC", Box::new(move |b: &mut Batch| boxed(asus_ec::AsusEc::detect(&s, b, driver))));
        let s = sys.clone();
        let adc = options.pmic_adc;
        add("DIMM sensors", Box::new(move |b: &mut Batch| boxed(dimm::Dimms::detect(&s, b, adc, driver))));
    }
    if options.gpu {
        add("Graphics", Box::new(|b: &mut Batch| boxed(gpu::Gpus::detect(b))));
    }
    if options.drives {
        add("Drives", Box::new(|b: &mut Batch| boxed(drives::Drives::detect(b))));
    }
    if options.network {
        add("Network", Box::new(|_: &mut Batch| boxed(Some(network::Network::new()))));
    }
    add("WHEA", Box::new(|_: &mut Batch| boxed(Some(whea::Whea::new()))));
    list
}

#[cfg(target_os = "linux")]
pub use linux::{board_voltages, factories, gpu_registers, setup};
