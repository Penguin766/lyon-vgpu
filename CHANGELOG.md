# Changelog

## 0.1.0 (2026-12-24)

The first public release.

- **Graphics**: Direct3D 11 and 12 (shader model 6 included) through UTM's
  Microsoft-signed `viogpu3d` driver and Neptune, run on the host by DXVK
  and vkd3d-proton; Vulkan through Venus, with a FIFO pacing layer for
  vsync. QEMU 11.2 with UTM's virtio-gpu work rebased, and guest RAM on
  transparent huge pages.
- **lyon-ctl**: create (an unattended install of Windows 11 IoT Enterprise
  LTSC, Enterprise LTSC or Pro, with Secure Boot, a TPM 2.0 and
  Microsoft-signed drivers only), start, stop, view, settings, guest
  tools, doctor, and an interactive terminal interface.
- **lyon-view**: the VM's window at the host screen's refresh rate, with
  vsync, borderless on demand, Windows following the window's size, and
  the keyboard grabbed.
- **Sharing**: the clipboard both ways (text, images, HTML, RTF, files),
  Caps/Num Lock, held keys repeating, and a host folder as drive Z:
  (virtiofs).
- **Games' mouse**: relative motion for games that hide or recentre the
  cursor, and for DirectInput games in exclusive mode.

Known limits are listed under "Next" in [docs/roadmap.md](docs/roadmap.md):
among them, a recentring game's camera jumps once as it takes the mouse,
the OVMF firmware paths are Arch Linux's, and only AMD GPUs with RADV have
been tested.
