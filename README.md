# lyon-vgpu

GPU-accelerated Windows 11 virtual machines on Linux, with no test-signed
drivers. Direct3D 11 and 12 in Windows run on the host's GPU: UTM's
Microsoft-signed `viogpu3d` driver passes the calls to the host, where DXVK
and vkd3d-proton execute them on Vulkan; Windows' Vulkan programs run
through Venus. The VM shows in its own window at the host screen's refresh
rate (120 Hz and up), borderless if you like, with the clipboard, lock keys
and game mouse capture shared.

It is the Windows counterpart of [reims-vgpu](https://github.com/steelbrain/reims-vgpu),
which does the same for macOS; the two install side by side and share no
files.

**Status: an early release (0.1.0), tested on one machine.** See
[docs/roadmap.md](docs/roadmap.md) for what works, what was measured and
what is still open, and [docs/architecture.md](docs/architecture.md) for how
it fits together and why.

## What works

- **Direct3D 11 and 12** (shader model 6 included) and **Vulkan** in
  Windows on the host's GPU: tested with Unigine Superposition, Godot 4
  and vkQuake (120 frames/s at vsync).
- **An unattended install** of Windows 11 IoT Enterprise LTSC, Enterprise
  LTSC or Pro from your own ISO, with Microsoft-signed drivers only: Secure
  Boot and a TPM 2.0, no test mode.
- **The window**: 120 Hz (or the host screen's rate) with vsync, borderless
  on demand, Windows following the window's size; the keyboard grabbed so
  Alt+Tab and the Windows key reach Windows.
- **Sharing**: the clipboard both ways (text, images, HTML, RTF, files),
  Caps/Num Lock, a host folder as drive Z: (virtiofs).
- **Games' mouse**: games that hide the cursor or recentre it get relative
  motion, as do DirectInput games in exclusive mode. (A recentring game's
  camera still jumps once as it takes the mouse; see the roadmap.)
- **lyon-ctl**, a command line and terminal interface: create, start, stop,
  settings, guest tools, `doctor`.

## Requirements

Tested on: CachyOS (Arch-based, kernel 7.4), KDE Plasma on Wayland, an AMD
Ryzen 9 7950X and a Radeon RX 6600 XT with Mesa's RADV driver.

- **Linux** with KVM (`/dev/kvm`) and `/dev/udmabuf`.
- **A GPU with a Vulkan driver** that Venus and DXVK can use. Only AMD with
  RADV is tested.
- **A Wayland desktop.** The keyboard grab uses the shortcuts-inhibit
  protocol (KWin has it); elsewhere Windows' own shortcuts may stay with the
  host.
- **Packages** (Arch names): `edk2-ovmf`, `swtpm`, `xorriso`, `7zip`,
  `openssl`, `curl`, `pipewire`; `virtiofsd` for shared folders. lyon-ctl
  reads OVMF from Arch's paths (`/usr/share/edk2/x64/`): on other
  distributions, expect to adjust them.
- **To build**: Rust (2024 edition), `git`, `gcc`, `clang`, `lld`, `llvm`,
  `ninja`, `pkg-config`, `glslang`, `bison`, `flex`, `uv`, and SDL3.
- **A Windows 11 ISO and licence**: the Enterprise LTSC 2024 ISO (for the
  default IoT Enterprise LTSC edition), or Microsoft's Windows 11 ISO for
  Pro. Windows is installed with generic keys that don't activate it.

## Install

```sh
scripts/install-host.sh                  # QEMU, virglrenderer, DXVK, vkd3d-proton: built into ~/.local/share/lyon-ctl
cargo install --path crates/lyon-ctl     # the command line and interface
cargo install --path crates/lyon-view    # the VM's window, started by lyon-ctl
lyon-ctl doctor                          # checks the host
```

Everything goes into `~/.local/share/lyon-ctl` and `~/.cache/lyon-ctl`:
nothing system-wide, no root. The first build takes a while (QEMU and the
graphics stack are compiled from source).

## Use

```sh
lyon-ctl create win11 --start            # unattended install from the LTSC ISO in ~/Downloads
lyon-ctl create win11pro --edition pro --start   # or Pro, from Microsoft's Windows 11 ISO
lyon-ctl start win11                     # later: start it, with its window
lyon-ctl stop win11                      # shut Windows down
lyon-ctl                                 # the interactive interface over all VMs
```

Setup runs in the VM's window, about 10 to 20 minutes, and lyon-ctl waits
for it. See [docs/lyon-ctl.md](docs/lyon-ctl.md) for all commands, the
window's keys (Ctrl+Alt+Super gives the keyboard and mouse back), shared
folders and settings.

## Data safety

lyon-ctl only ever writes inside its own folders: `create` never touches an
existing VM, Setup only partitions the VM's own new disk, a reboot never
restarts Setup over an installed Windows, and `stop` shuts Windows down
rather than cutting power. The details are in
[docs/lyon-ctl.md](docs/lyon-ctl.md#data-safety).

## Credits and license

lyon-vgpu stands on [UTM](https://github.com/utmapp/UTM)'s paravirtual
graphics work (osy's `viogpu3d` driver, Neptune, and the DXVK and
vkd3d-proton forks), [QEMU](https://www.qemu.org/),
[virglrenderer](https://gitlab.freedesktop.org/virgl/virglrenderer), Red
Hat's [virtio-win](https://github.com/virtio-win/virtio-win-pkg-scripts)
drivers and [WinFsp](https://winfsp.dev/).

lyon-vgpu's own code is under the [MIT license](LICENSE). The patches in
`patches/` are under the licenses of the projects they change; see
[THIRD-PARTY.md](THIRD-PARTY.md). Microsoft and Windows are trademarks of
the Microsoft group of companies; lyon-vgpu is not affiliated with
Microsoft or UTM.
