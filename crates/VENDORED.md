# Vendored crates

`roch-core`, `roch-nvidia`, `roch-amd`, `roch-intel` and `roch-amdgpu` are copied unchanged from
Roch GPU, https://github.com/1xroch/Roch-GPU, at commit `fd4e1305a4972a6aee55c7560814d716a5d9d428`
("Thermal limit holds under a voltage cap; per-card state and seeding"), the audit fixes after
1.1.6. Each directory's git tree is identical to that commit's. No edits are carried on top of
them: the earlier `roch-amd` PCIe changes and the older `GpuDevice` fields `roch-amdgpu` was
adapted to are all in Roch GPU at that commit.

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
