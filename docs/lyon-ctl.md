# lyon-ctl

`lyon-ctl` creates and runs lyon-vgpu's Windows VMs. It is installed as
`~/.cargo/bin/lyon-ctl` (`cargo install --path crates/lyon-ctl`) and keeps
everything under `~/.local/share/lyon-ctl` and `$XDG_RUNTIME_DIR/lyon-ctl`.

```sh
lyon-ctl doctor                      # check the host and the install
lyon-ctl create win11 --start        # make a VM and install Windows into it
lyon-ctl list
lyon-ctl status win11                # with the guest's version, once the agent runs
lyon-ctl stop win11                  # Windows shuts down; --force cuts power
lyon-ctl set win11 --resolution 2560x1440 --memory 24G
lyon-ctl set win11 --refresh 60      # a fixed rate; auto (the default) follows the screen
lyon-ctl command win11               # the exact QEMU command, as a shell script
lyon-ctl view win11                  # open the window of a running VM again
lyon-ctl view win11 --borderless     # … filling the screen, this time
lyon-ctl set win11 --borderless true # always borderless
lyon-ctl guest-tools win11           # install or update lyon-agent, Vulkan vsync and Edge's WebGPU shortcut in the guest
lyon-ctl set win11 --clipboard false # keep the clipboards apart
lyon-ctl set win11 --dxil false      # D3D12 without shader model 6 (on for new VMs)
lyon-ctl set win11 --share ~/Shared  # a host folder as Windows' Z: (~/Shared:ro: read-only; none: no share)
```

## The interface

`lyon-ctl` with no command opens an interactive interface in the terminal,
after reims-ctl's: the VMs in a list (state, Windows, CPUs, memory), the
selected one's details beside it (the guest's Windows from its agent, the
refresh rate it runs at, its GPU and display settings, its folder), a status
line, and the main keys. States are read again every second.

| key | |
|---|---|
| ↑ ↓, j k | choose a VM |
| Enter | its menu: what can be done with it now |
| n | create a VM (a form; empty installer: the ISO in ~/Downloads) |
| s / v / x | start it / open its window again / shut it down |
| K | power it off at once (asks first) |
| e | edit its settings (a form; they apply at its next start) |
| g | install or update the guest tools |
| E | take the install media out (asks first) |
| l | its logs, Tab for the next (QEMU's, the window's, Setup's) |
| c | the script that starts it |
| D | `lyon-ctl doctor` |
| r | read everything again |
| ? | help |
| q, Esc | quit |

Starting, stopping, creating and the like run on threads of their own: the
list says what each VM is doing, and its details show the steps. While a
started VM installs Windows, the interface waits for Setup as `start` does,
then takes the install media out. Quitting asks first while anything runs.
Creating, starting, ejecting and installing the guest tools finish before
lyon-ctl exits. A shutdown and the wait for Setup go on without it: start
the VM again, or open the interface, and lyon-ctl waits for Setup again. VMs
run on after lyon-ctl ends.

The edit form saves only the fields you changed, onto the settings as they
are when you save, so it never undoes a change made meanwhile. QEMU's
environment (`set --env`) stays on the command line.

## The window

`start` opens the VM's window, `lyon-view` (`cargo install --path
crates/lyon-view`, found beside `lyon-ctl` or on `PATH`), on QEMU's D-Bus
display (`display.kind = "lyon"`, the default; `set --display gtk|sdl|none`
uses QEMU's own windows or none instead). It opens at the VM's
`--resolution` in pixels, and Windows takes the window's size whenever it
changes: resize the window, or go borderless, and the guest's resolution
follows. The display runs at your screen's refresh rate (`--refresh auto`,
the default; `lyon-ctl status` shows it). After you change the screen's
mode, or move the window to a screen with another rate, the window offers
Windows the new rate, which Windows takes when it next restarts (the
window's log says so); the VM keeps running. `--refresh HZ` fixes the rate
instead.

| keys | |
|---|---|
| everything, Alt+Tab and Super included | Windows, while the window has the keyboard |
| Ctrl+Alt+Super | gives the desktop its shortcuts back until you click the window again |
| Ctrl+Alt+Super+F | borderless full screen on and off |

**Caps Lock and Num Lock** in Windows follow your keyboard's: toggle one
while another window has the keyboard, or let Windows reset Num Lock at
logon, and Windows matches your keyboard again within about a second of the
window having the keyboard.

**Clipboard.** Copy on one side, paste on the other: text and images, both
ways. Windows gets the host's clipboard whenever the window gains the
keyboard, and the host gets each copy made in Windows. `lyon-ctl set NAME
--clipboard false` keeps them apart.

**Games.** When a game in Windows hides the cursor (a first-person game
taking the mouse), the window locks the host's pointer and gives the game
the mouse's raw motion; when the cursor shows again, the pointer is free and
where Windows' cursor was. Ctrl+Alt+Super takes the mouse back at any time;
a click in the window hands it to the game again.

Both need **lyon-agent** in Windows. New VMs get it at first logon; for one
installed before, run `lyon-ctl guest-tools NAME` while it runs (and, if it
says so, restart the VM once with `lyon-ctl stop` / `start`, which gives it
the relative mouse and the agent's port). It runs at logon for every
administrator account; in a standard account it cannot reach the host.

lyon-agent also holds Windows' timer at 1 ms for every program, so Vulkan
apps don't wait 16 ms at a time (see architecture.md). That needs one
restart of Windows after the first install. To keep the 15.6 ms default for
everything but lyon-agent, set `GlobalTimerResolutionRequests` to 0 under
`HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\kernel` in
Windows, then restart it.

To try it without a game, run
`powershell -ExecutionPolicy Bypass -File C:\lyon\pointer-test.ps1` in
Windows (`guest/pointer-test`): it holds the mouse as a game does and counts
the raw motion.

Closing the window leaves Windows running; `lyon-ctl view NAME` opens it
again, and `lyon-ctl stop NAME` shuts Windows down. When the VM ends, its
window closes. The viewer logs to `logs/viewer.log` in the VM's folder.

**WebGPU in Edge.** Edge leaves WebGPU off for this VM's GPU. New VMs get
"Microsoft Edge (WebGPU)" in the Start menu at first logon, and
`lyon-ctl guest-tools NAME` adds it to one installed before. It opens Edge
with WebGPU on, on Dawn's D3D11 backend (the D3D12 one loses its device at
the first canvas; see architecture.md). It uses a profile of its own,
`%LOCALAPPDATA%\lyon\edge-webgpu`, because Edge ignores command-line
switches when it's already running. So bookmarks and sign-ins are separate
from the normal Edge profile.

**OpenGL, and Vulkan's first GPU.** The guest driver has no OpenGL, so the
first program that asks for it (FurMark, for one) fails, and Windows then
installs Microsoft's OpenGL Compatibility Pack from the Store by itself:
from the next start, programs get OpenGL 4.2 on the GPU. The pack also
brings Dozen, a Vulkan driver on D3D12 that Windows would list ahead of the
real GPU. New VMs hide it at first logon, and `lyon-ctl guest-tools NAME`
hides it in one installed before (`VK_LOADER_DRIVERS_DISABLE=*dzn*`, for
every program; `guest/vk-drivers/install.ps1 -Remove` undoes it).

**Shared folder.** `lyon-ctl set NAME --share ~/Shared` gives Windows a
host folder as drive Z:, from the next start. Add `:ro` to keep Windows
from changing it, and use `--share none` to take it away. After the first
start with a share, run `lyon-ctl guest-tools NAME` once. That installs
WinFsp, Red Hat's viofs driver (Microsoft-signed) and the service that
mounts Z:. Z: then comes back by itself at every boot.

- **Speed:** about 2–3 GB/s copying from Z:, 1.3 GB/s copying to it, and
  500 small files written in 2 s.
- **Names and owner:** names are case-insensitive, as Windows programs
  expect. Files Windows writes belong to you on the host.
- **On the host:** the system's `virtiofsd` (`doctor` checks it's
  installed) runs as you, in a sandbox, next to QEMU. It exits with the VM.
- **What can't be shared:** `set` refuses a folder that holds or sits
  inside lyon's or reims-vgpu's data (VM disks live there). That includes
  `/` and your whole home folder.
- **The driver is virtio-win 0.1.285, not the newest 0.1.302.** On 0.1.302,
  about half of all 1 GiB reads failed with "Error performing inpage
  operation". Red Hat fixed that driver bug in October 2026, but no release
  has the fix yet. guest-tools replaces a 0.1.302 viofs if one is installed.
- **Long names:** 0.1.285's service stops on a file name longer than about
  256 UTF-8 bytes (around 130 accented or 85 CJK characters). Only that
  operation fails: Windows restarts the service within a second.
- **Read-only shares and delete:** Windows reports deleting a file as
  successful, because it deletes on close and the refusal comes too late.
  The file stays, on both sides.
- **Checking it:** `tests/guest/virtiofs/check.py NAME` tests the share
  the VM runs with, from the host, and prints PASS or FAILED.

## create

`create NAME` makes `vms/NAME/`:

| File | What |
|---|---|
| `vm.toml` | settings (`set` changes them; they apply at the next start) |
| `disk.qcow2` | the system disk, 128G by default, allocated as it fills |
| `OVMF_CODE.fd`, `OVMF_VARS.fd` | Secure Boot firmware; variables enrolled with Microsoft's KEK and db (2011 and 2023) and a platform key of our own |
| `tpm/` | swtpm's TPM 2.0 state |
| `setup.iso` | the answer file and drivers; deleted once Windows is installed |
| `cache/` | DXVK's and vkd3d-proton's shader caches (QEMU also runs in the VM's folder) |
| `logs/` | `qemu.log` (and `qemu.prev.log`; DXVK's and vkd3d-proton's messages are in it), `swtpm.log`, `firstlogon.log` |

Options: `--iso` (default: the edition's ISO in `~/Downloads`, if there is
exactly one),
`--cpus 8`, `--memory 16G`, `--disk 128G`, `--resolution 1920x1080`,
`--refresh auto`, `--user` (default: your user name), `--password` (default:
none), `--locale en-US`, `--keyboard 0409:00000409`, `--edition iot|enterprise|pro`,
`--no-gpu-driver`, `--start`.

**Editions.** `iot` (the default) and `enterprise` come from the Windows 11
Enterprise LTSC 2024 ISO. `pro` comes from Microsoft's Windows 11 ISO
(`Win11_25H2_English_x64.iso` from microsoft.com/software-download/windows11,
or the consumer or business editions' ISO), which holds several editions:
Setup installs the one named *Windows 11 Pro*. Pro is installed with
Microsoft's generic Pro key, which doesn't activate it: Windows runs
unactivated (a watermark, personalization locked) until you enter your own
key in Settings > System > Activation. Before making anything, `create`
reads the ISO's list of editions (a second or so) and stops if the one asked
for isn't there.

### The install

The setup ISO holds:

- `autounattend.xml`: Windows Setup's answer file. The edition's image
  (image 1, Enterprise LTSC, of the LTSC media; *Windows 11 Pro* by name on
  the Windows 11 media) onto disk 0, the VM's own empty virtio disk, with
  the edition's setup key (Microsoft's published GVLK for Enterprise LTSC
  2024, the generic key for Pro), a local administrator account, no
  online-account or privacy screens, the host's time zone when it is a
  common one, and no BitLocker device encryption (see Data safety).
- `$WinPEDriver$/`: viostor, NetKVM, vioserial, viorng from virtio-win
  0.1.302. Setup loads drivers from that folder on any drive.
- `lyon/firstlogon.ps1`, run once at the first logon:
  1. installs the viogpu3d GPU driver with `pnputil`;
  2. for `iot`, installs the generic Windows 11 IoT Enterprise LTSC 2024 key,
     which turns Enterprise LTSC into IoT Enterprise LTSC at the next start
     (the media has no IoT image; this key doesn't activate Windows);
  3. turns off sleep, hibernation and Fast Startup;
  4. installs the QEMU guest agent, last;
  5. restarts Windows once.

`lyon-ctl start` (and `create --start`) waits for the guest agent to answer,
which means the first-logon script has finished. It then copies
`C:\lyon\firstlogon.log` into `logs/`, takes both ISOs out, and marks the VM
installed. If you stop waiting (Ctrl-C), the VM keeps running, and the next
`lyon-ctl start NAME` or `lyon-ctl status NAME` finishes this step.

Every guest kernel driver is checked before it goes on the media: its
catalog must be signed by *Microsoft Windows Hardware Compatibility
Publisher*. Downloads are pinned by SHA-256.

## Data safety

- `create` never touches an existing folder, and the answer file only ever
  partitions the VM's own new disk.
- Enter is pressed at the "boot from CD or DVD" prompt **only while the disk
  is still empty** (under 16 MiB allocated), so a reboot can never restart
  Setup over an installed Windows. Once installed, the disk boots first and
  the installer is gone.
- QEMU runs detached (its own session, reparented away from `lyon-ctl`):
  closing the terminal, Ctrl-C or killing `lyon-ctl` never kills the VM.
- Closing QEMU's window does nothing (`window-close=off`). Stop the VM with
  `lyon-ctl stop`, which presses the ACPI power button and waits for Windows
  to shut down. `--force` cuts power and is only for a hung guest.
- No S3/S4 in the firmware, and no hibernation or Fast Startup in Windows,
  so Windows is never left half-asleep with its disk inconsistent.
- The disk uses the page cache (`cache.direct=off`) with flushes passed
  through. On btrfs, O_DIRECT writes of buffers the guest changes while they
  are in flight later fail their checksums.
- QEMU locks the disk image, so a second QEMU can't open it.
- A shared folder can never contain or sit inside lyon's or reims-vgpu's
  data, so Windows can't reach a VM's disk image through Z:.
- No BitLocker device encryption on new VMs (`PreventDeviceEncryption`, set
  during Setup). Windows 11 24H2 turns it on by itself at the end of Setup;
  once protected, the disk would open only with the VM's virtual TPM state
  (`tpm/`), or the recovery key. VMs made before this have it on with
  protection off (`manage-bde -status C:` in Windows), which keeps the key
  on the disk unprotected, so nothing is lost with `tpm/`, unless
  something (signing in with a Microsoft account, for one) turns protection
  on.
