# Third-party software

lyon-vgpu's own code is under the MIT license (`LICENSE`). It builds on,
patches and downloads the projects below, which keep their own licenses.

## Patches in this repository

Each patch in `patches/` is a change to another project and is under that
project's license, as is the patched program `scripts/install-host.sh` builds.

| Folder | Project | License |
|---|---|---|
| `patches/qemu/` | [QEMU](https://www.qemu.org/) 11.2.0. Most patches are [UTM](https://github.com/utmapp/UTM)'s virtio-gpu work (osy and contributors), rebased; the rest are lyon-vgpu's | GPL-2.0 (QEMU's `COPYING`) |
| `patches/virglrenderer/` | [virglrenderer](https://gitlab.freedesktop.org/virgl/virglrenderer), UTM's Neptune branch | MIT |
| `patches/dxvk/` | [DXVK](https://github.com/doitsujin/dxvk), osy's fork | zlib |
| `patches/vkd3d-proton/` | [vkd3d-proton](https://github.com/HansKristian-Work/vkd3d-proton), osy's fork | LGPL-2.1 |

## Generated data

`crates/lyon-view/src/keymap.rs` is generated from QEMU's
[keycodemapdb](https://gitlab.com/keycodemap/keycodemapdb) (`keymaps.csv`),
whose generated output may be used under the 3-clause BSD license:

    Copyright (c) Individual contributors.
    All rights reserved.

    Redistribution and use in source and binary forms, with or without
    modification, are permitted provided that the following conditions are met:

        1. Redistributions of source code must retain the above copyright notice,
           this list of conditions and the following disclaimer.

        2. Redistributions in binary form must reproduce the above copyright
           notice, this list of conditions and the following disclaimer in the
           documentation and/or other materials provided with the distribution.

        3. Neither the name of PyCA Cryptography nor the names of its contributors
           may be used to endorse or promote products derived from this software
           without specific prior written permission.

    THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
    ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
    WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
    DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR
    ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
    (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
    LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON
    ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
    (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
    SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

## Fetched while building or setting up a VM (not in this repository)

- Built from source by `scripts/install-host.sh`: QEMU, virglrenderer
  (UTM's branch), DXVK and vkd3d-proton (osy's forks), and their
  dependencies, each under its own license.
- Downloaded by `lyon-ctl` and checked against pinned SHA-256 hashes, for
  Windows: Red Hat's [virtio-win](https://github.com/virtio-win/virtio-win-pkg-scripts)
  drivers and QEMU guest agent, UTM's Microsoft-signed `viogpu3d` driver,
  and [WinFsp](https://winfsp.dev/) (shared folders only).
- Windows itself comes from the user's own ISO and licence.

Microsoft, Windows and Direct3D are trademarks of the Microsoft group of
companies. lyon-vgpu is not affiliated with or endorsed by Microsoft, UTM,
Red Hat or the projects above.
