# lyon-vgpu

GPU-accelerated Windows 11 VMs on Linux, the Windows counterpart of
reims-vgpu. Direct3D 11/12 in the guest runs on the host's GPU through UTM's
Microsoft-signed `viogpu3d` driver (no test mode) and Neptune, executed on
the host by DXVK-native and vkd3d-proton on Vulkan.

See [docs/architecture.md](docs/architecture.md) for how it fits together and
why, and [docs/roadmap.md](docs/roadmap.md) for where it stands.

## Build the host stack

```sh
scripts/install-host.sh
```

Installs into `~/.local/share/lyon-ctl` only. Nothing system-wide, no root,
nothing shared with reims-vgpu.

## Install the tools

```sh
cargo install --path crates/lyon-ctl    # the CLI: create, start, stop, view, …
cargo install --path crates/lyon-view   # the VM's window, started by lyon-ctl
lyon-ctl doctor
lyon-ctl create win11 --start           # unattended Windows 11 LTSC install
lyon-ctl create win11pro --edition pro --start   # or Pro, from Microsoft's Windows 11 ISO
```

See [docs/lyon-ctl.md](docs/lyon-ctl.md) for the commands and the window's
keys.
