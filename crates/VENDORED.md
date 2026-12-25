# Vendored crates

`roch-core`, `roch-nvidia`, `roch-amd`, `roch-intel` and `roch-amdgpu` come from Roch GPU,
https://github.com/1xroch/Roch-GPU, first copied at commit `fd4e1305a4972a6aee55c7560814d716a5d9d428`.
They are no longer identical to it: both projects have changed them since, and not every Roch GPU change
is here. `diff -r` against a Roch GPU checkout shows what differs.

These edits to `roch-amd` were made in both at the same time: its ADLX reader checks where an interface's
method table ends before calling into it (the RX 7900 launch driver crashed it), dedicated VRAM comes from
ADL, ADLX's slow sample is kept for 10 seconds when only shared memory or the intake needs it, and an
RX 7900's thermal throttling reads 0 while its hot spot is under 90 °C.

`roch-nvidia` and `roch-core` got the same edits in both when NVIDIA cards were added on Linux: the driver's
Linux libraries are loaded, the card's fan speeds come from NVAPI's client fan coolers there, and the
temperature registers can be read by a helper that runs as root (`read_registers`,
`private::is_temperature_register`).

They are copied rather than referenced so this repository builds on its own. Roch Monitor calls only
their read paths: `GpuBackend::initialize`, `devices`, `capabilities`, `read_telemetry` and
`measure_extra_clocks`. None of the setters is reachable from `roch-sensors`.

To update them, copy the corresponding directories from a newer Roch GPU checkout (`rsync -a
--delete`, then touch the files so cargo rebuilds them, since rsync keeps their older times), then
run `cargo test`, `cargo check --target x86_64-pc-windows-msvc` and `RochMonitor --dump` on the
operating system with the card. Taking the trees from git instead keeps each file byte for byte,
line endings included, and checks out fresh times: `git fetch <Roch GPU> main`, then for each
crate `git rm -r -q crates/<crate>` and `git read-tree --prefix=crates/<crate>/ -u
FETCH_HEAD:crates/<crate>`.
