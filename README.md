# Roch Monitor 1.1.0

[![CI](https://github.com/1xroch/Roch-Monitor/actions/workflows/ci.yml/badge.svg)](https://github.com/1xroch/Roch-Monitor/actions/workflows/ci.yml)

A read-only hardware monitor for Windows and Linux showing live **current, minimum, maximum, and average** readings for CPU, memory, motherboard, GPUs, drives, network, and WHEA errors in one fast Rust window.

It combines **Roch Viewer**'s board/SMBus/MCHBAR sensor transports, **Roch GPU**'s native NVIDIA/AMD/Intel backends, and HWiNFO-style per-core temperatures, clocks, VIDs, and effective clocks. No settings are ever modified; MSRs are read-only.

## What's new in 1.1.0

- **NVIDIA cards on Linux:** clocks, voltages, power, load, fans, memory and PCIe through NVIDIA's own driver, with an RTX 50 card's hot spot and memory chip temperatures once `sudo ~/.local/bin/rochmonitor setup` has been run.
- **Gigabyte X870 AORUS TACHYON ICE on Linux:** the board's temperatures, voltages and fans, which no kernel driver reads.
- **CPU power on Linux:** `sudo ~/.local/bin/rochmonitor setup --cpu-power` lets you see it without running the window as root.
- **MSI X299 PRO on Linux:** the board's sensors have their proper names and scales.
- **Fixes:** on Wayland the window no longer closes when the mouse is unplugged or switched away by a KVM, graphs of steady readings no longer repeat a label on the axis, and the Scale slider no longer runs away from the mouse.

## What's new in 1.0.3

- **Much lower idle CPU use with Radeon cards:** video memory comes from a faster driver call. On an RX 7900 XT with AMD's launch driver the window went from about 11 % of one core to under 1 %.
- **Intel X299 (Core X):** package and DRAM power, the mesh clock, and the MSI X299 PRO's voltages, temperatures and fans.
- **Opens where you closed it** (Windows), with a switch in Settings.
- **Fixes:** Start with Windows hides the window in the tray again, a crash with AMD's December 2022 driver, a false thermal throttling reading on RX 7900 cards, and processor load rows that could swap names.

## Install

- **Windows:** download `RochMonitor.exe` from [Releases](https://github.com/1xroch/Roch-Monitor/releases/latest) and run it (see [Windows prerequisites](#windows-prerequisites)).
- **Linux (x86-64, glibc 2.35+):** download `RochMonitor-<version>-linux-x86_64.tar.gz` from [Releases](https://github.com/1xroch/Roch-Monitor/releases/latest), extract it, and run `./install.sh` (installs `rochmonitor` to `~/.local/bin` and adds a launcher entry without root).

## What it monitors

| Device | Windows | Linux |
| --- | --- | --- |
| **System** | Physical/virtual memory used, available, load | Physical memory, swap, commit (`/proc/meminfo`) |
| **CPU** | Per-core temps, clocks, VIDs, per-thread effective clocks, package/IA power, throttling flags (PawnIO MSRs + MCHBAR; AMD Ryzen 9000 SMU PM table, SVI3 rails, C0/C1/CC6 residency, PPT/TDC/EDC) | Per-thread load, cpufreq clocks, hwmon temps, powercap package power (the kernel keeps it to root: `sudo ~/.local/bin/rochmonitor setup --cpu-power` lets you read it) |
| **Motherboard** | Temps, voltages (Vcore, SA, DRAM, AUX, +12V/+5V/+3.3V), fans & duty (Nuvoton NCT668x/NCT679x, ITE, ASUS EC) | Kernel hwmon temps, fans, voltages, currents, power (load the chip's driver first where nothing does: `nct6775` on most ASUS, ASRock and MSI boards, `it87` on most Gigabyte ones); optional root collector for the board's own chip on Gigabyte Z890 AORUS TACHYON ICE (rails) and X870 AORUS TACHYON ICE (temperatures, rails and fans), where no kernel driver knows it (`sudo ~/.local/bin/rochmonitor setup` removes password prompts) |
| **Memory & DIMMs** | Data rate, MCLK, UCLK (MCHBAR); DDR4 thermal sensors; DDR5 SPD hub temps & PMIC VDD/VDDQ/VPP/VIN/LDO/power (SMBus) | Supported DDR4/DDR5 hwmon temperature sensors |
| **GPUs** | Temps, voltages, clocks, load, power, rail currents, fans, VRAM, PCIe link, limiters (NVIDIA NVAPI/NVML, AMD ADL/ADLX, Intel IGCL) | Full AMD telemetry (`amdgpu`); NVIDIA through its own driver (NVAPI/NVML), with an RTX 50 card's hot spot and memory chip temperatures once `sudo ~/.local/bin/rochmonitor setup` has been run, as the driver keeps those to root; hwmon readings for other GPUs |
| **Drives & Network** | NVMe/SATA temps, activity, read/write rates; adapter throughput & totals | NVMe/SATA hwmon temps, disk rates/activity; interface rates & totals |
| **Hardware errors** | Windows WHEA events since boot | — |

Missing hardware sensors stay hidden rather than showing fake zeros. Confirmed against HWiNFO on MSI PRO Z790-P WIFI DDR4 (14900KF), MSI Z790MPOWER (14600KF), and Gigabyte X870 AORUS TACHYON ICE (9850X3D). On MSI X299 PRO (i9-10900X) the board, clocks and package power were confirmed against CPU-Z; DIMM temperatures are not read there, as the modules are on the processor's own SMBus.

## Usage

- **Graphs:** click any sensor to graph it; **Ctrl+click** to overlay sensors sharing a unit.
- **Navigation:** click a device heading or `+N` row to fold/expand; right-click a sensor to hide, reset stats, copy, or pin to the Windows tray; **Ctrl+F** searches; **Ctrl+R** resets stats.
- **Logging & reports:** **Log CSV** writes HWiNFO-style logs to `Documents\Roch Monitor` (`~/Documents/Roch Monitor` on Linux); **Save report** exports the current table; **Sources** shows active backends and poll timing.
- **Settings (⚙):** themes, color schemes, custom light/dark colors, installed fonts, layout/scale, always-on-top, opacity, opening where it was closed, poll interval (250 ms–10 s), tray value icons, and Windows sign-in autostart. Saved in `%APPDATA%\RochMonitor\settings.json` (`~/.config/RochMonitor` on Linux).

### Command line

```console
RochMonitor.exe --dump                    # sample 3 s and print table
RochMonitor.exe --dump --json             # JSON output
RochMonitor.exe --log out.csv --seconds 600
RochMonitor.exe --minimized               # start in Windows tray
RochMonitor.exe --help
```

On Linux the program is `rochmonitor`, and `rochmonitor setup --status` says what is set up.

## Windows prerequisites

- **Windows 10/11 x64** with administrator rights for kernel-driver sensors (declining UAC still shows CPU load/clocks, GPUs, drives, network, and WHEA).
- **[PawnIO](https://pawnio.eu) (recommended):** used for MSRs, MCHBAR, Super I/O, SMBus, EC, and AMD RyzenSMU via bundled signed modules (`crates/roch-sensors/res/pawnio`).
- **`inpoutx64` (optional fallback):** place `inpoutx64.dll` and `inpoutx64.sys` from [Highresolution Enterprises](https://www.highrez.co.uk) beside `RochMonitor.exe` if not using PawnIO (`--driver pawnio` disables fallback).

## Build from source

With stable Rust:

```console
cargo build --release --locked -p roch-monitor
cargo test --workspace --locked
```

Output: `target\release\RochMonitor.exe` (Windows) or `target/release/RochMonitor` (Linux; run `packaging/linux/install.sh` to install locally).

## Licence

GPL-3.0-or-later — see [LICENSE](LICENSE) and [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

Created by **Roch Studio / [@1xroch](https://x.com/1xroch)** · [YouTube](https://www.youtube.com/@MateoPcTech) | [X](https://x.com/1xroch) | [Discord](https://discord.gg/KfzExpKQHB)
