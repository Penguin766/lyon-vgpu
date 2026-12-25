# lyon-vgpu architecture

lyon-vgpu runs GPU-accelerated Windows 11 VMs on a Linux host. It is the Windows
counterpart of [reims-vgpu](https://github.com/steelbrain/reims-vgpu) (macOS guests) and is installed beside it without
sharing any file, binary, socket or QEMU build with it.

## Why this shape

Windows 11 x64 only loads a kernel-mode display driver (WDDM KMD) that
Microsoft has signed, unless test signing is on. Test signing is ruled out for
this project, so we cannot ship a guest kernel driver of our own the way
reims-vgpu ships macOS kexts. We reuse one that is already signed:

UTM's **viogpu3d** (`utmapp/viogpu-wddm` + `utmapp/mesa`, packaged by
`utmapp/build-viogpu3d`). Its release `viogpu3d-x64-signed.zip` (v0.6,
2026-11-17) carries a catalog signed by *Microsoft Windows Hardware
Compatibility Publisher* (attestation signing), which Windows 11 accepts with
Secure Boot on and test signing off. It binds the stock virtio-gpu device,
`PCI\VEN_1AF4&DEV_1050`.

The package holds:

| File | Role |
|---|---|
| `viogpu3d.sys` | WDDM kernel driver for virtio-gpu (3D, blob resources, vsync from EDID refresh) |
| `neptune_umd.dll`, `neptune_umd_x86.dll` | **Neptune**: D3D11/D3D12/DXGI user-mode driver that remotes the D3D COM API to the host (like Venus does for Vulkan) |
| `vulkan_virtio.dll` | **Venus** Vulkan ICD |
| `vgpusrv.exe`, `viogpuap.exe` | helpers of the KMD |

`utmapp/d3dmetal-native` is the macOS host backend that executes Neptune's
D3D calls on Apple's D3DMetal. It does not run on Linux (no Metal, Apple-only
framework). On Linux, UTM's virglrenderer branch `staging/neptune-linux`
executes the same Neptune stream on **DXVK-native** (D3D11/DXGI) and
**vkd3d-proton** (D3D12), both on Vulkan, which is the host side we use.

## Stack

```
Windows 11 guest
  app ─ D3D11/D3D12 ─> neptune_umd.dll ──┐      app ─ Vulkan ─> vulkan_virtio.dll (Venus)
                                         │                         │
  dwm ─ present ──> shared blob ─────────┤                         │
                                         v                         v
                               viogpu3d.sys (signed WDDM KMD)  ── virtio-gpu, capsets 7 (Neptune), 4 (Venus)
─────────────────────────────────────────────────────────────────────────────────────── VM boundary
Linux host
  QEMU (our build) virtio-vga-gl/virtio-gpu-gl, blob=on, hostmem, edid with refresh rate
    └─ virglrenderer (UTM staging/neptune-linux): Neptune renderer + Venus
          ├─ libd3d11.so / libdxgi.so   (our DXVK-native fork: dmabuf shared resources, headless WSI)
          ├─ libvkd3d-proton-d3d12.so   (our vkd3d-proton fork: dmabuf heap import, shared handles)
          └─ Vulkan: RADV (RX 6600)
  QEMU -display dbus (p2p) ─ scanout dmabufs ─> lyon viewer (Vulkan/SDL3, 120 Hz, borderless)
  lyon-ctl: TUI + CLI, VM lifecycle, Windows install, host stack install
```

## Host components and pins

`scripts/install-host.sh` builds all of these, at the commits it pins, into
`~/.local/share/lyon-ctl` (sources and build trees in `~/.cache/lyon-ctl`):

| Component | Source | What it adds over upstream |
|---|---|---|
| DXVK-native | `osy/dxvk` master + lyon's `patches/dxvk/` | lyon's: no in-pass copy fast path for images that cannot move (0001: it logged three error lines per copy on every shared image), fence events fired in value order (0002, see D3D11 and D3D12); osy's: headless WSI (`DXVK_WSI_DRIVER=Headless`); textures and fences shared as dmabuf descriptors; linear export for scanout; `dxvk_d3d11_buffer_bind_external_fd` / `_external_cookie` (DYNAMIC buffers on guest dmabufs); `dxvk_set_executable_path` |
| vkd3d-proton | `osy/vkd3d-proton` branch `neptune`, with dxil-spirv moved to upstream 5544e408, plus lyon patches 0001 (programmable sample positions tier 1) and 0002 (timestamps at `VKD3D_TIMESTAMP_FREQUENCY`) | dmabuf texture export, `vkd3d_open_existing_heap_from_dmabuf` |
| directx-native | `osy/directx-native` (meson wrap) | the shared-resource descriptor contract all three agree on |
| virglrenderer | `utmapp/virglrenderer` `dd0652b` (branch `macos-next`, the commit UTM 5.0.9 ships) | Neptune renderer (capset 7) beside Venus, render server; lyon's `patches/virglrenderer/`: `VKR_DEBUG=cached_maps` (0001, see Vulkan below), a frame-latency limit (0002, see D3D11 and D3D12), `NPT_CAPSET_DXIL` for the DXIL capset bit alone (0003, same section), the ring thread polling closely after its last command (0004, same section), command lists created closed with their Reset deferred (0005, same section), the ring head published only when something waits on it (0006, same section), a per-ring executor behind `NPT_RING_EXECUTOR` (0007, same section), `NPT_TRACE_DIR`, a timeline of the commands that order GPU work (0008, for `tests/host/fg-timeline`), list replay on worker threads behind `NPT_RING_EXEC_WORKERS` (0009, same section), the executor publishing its done position in batches (0010, same section); `host/vk-priority`, a Vulkan layer for the render servers (same section) |
| QEMU | the 11.2.0 release + `patches/qemu/` | UTM's virtio-gpu changes, ported from UTM's QEMU 10.0.12 with their authors kept (0001–0014): `virtio-gpu-gl` `neptune=on`, async fences for the render server, fences of a dead context retired, `refresh_rate=<mHz>`, the VGA screen kept until a real scanout, cheap flip-chain re-presents, EDID and USB fixes; lyon's: blob scanouts marked linear (0015), 2D surfaces as memory to a D-Bus listener that asks (0016), pointer input from both tablet and mouse (0017), GL scanouts without a modifier sent as linear copies (0018), a guest-agent client that leaves mid-reply no longer hangs the Windows agent (0019), guest RAM in a memfd aligned to 2 MiB so it takes transparent huge pages (0020) |

**The host renderer has to speak the guest driver's protocol.** viogpu3d
v0.6 (2026-11-17) matches virglrenderer `dd0652b`, the commit UTM 5.0.9
(2026-11-16) pins. `dev/neptune-next` is ahead of every released guest
driver: with it, the guest's first `D3D11CreateDevice` is refused as
"malformed arguments" and later commands decode as garbage. The wire version
(`NPT_PROTOCOL_WIRE_VERSION`, 2 in both) doesn't tell them apart. Bump the
renderer only together with a viogpu3d release. The older
`staging/neptune-linux` branch speaks an earlier form of the DXVK contract
(`dxvk_shared_resource.h`); don't use it with the current forks.

DXVK must be built with `-Dnative_headless=true` (the Headless WSI is
opt-in; without it DXGI fails with "Failed to initialize WSI"), and DXVK and
vkd3d-proton with an `$ORIGIN` runpath, because the renderer `dlopen`s them by
path and they load their siblings (`libdxvk_dxgi.so.0`,
`libvkd3d-proton-d3d12core.so`).

The renderer loads the D3D libraries at runtime; QEMU is started with
`NPT_D3D11_LIBRARY_PATH=…/libdxvk_d3d11.so`,
`NPT_DXGI_LIBRARY_PATH=…/libdxvk_dxgi.so` and
`NPT_D3D12_LIBRARY_PATH=…/libvkd3d-proton-d3d12.so`.

Build quirks: QEMU is built with `-Wno-error`, so a newer GCC's warnings
don't fail it; spice is off (the viewer uses `-display dbus`). `widl` (for vkd3d-proton) and
`gdbus-codegen` (for `-display dbus`) are built into `tools/` rather than
installed system-wide.

## D3D11 and D3D12

`tests/guest/d3dtest/lyon-d3dtest.c` checks both APIs in the guest. Build it,
with `lyon-vktest` (below), using `scripts/build-guest-tests.sh`. It needs no
Windows SDK and no download: headers come from Wine's IDL through `widl` and
from DXVK's copy of the Vulkan headers, shaders go through
`glslangValidator`, import libraries come from `llvm-dlltool`, and the build
is `clang` plus `lld-link`, with no C runtime. The two programs share
`tests/guest/common/lyon-test.h`.
Copy it into the guest and run it in the user's session (a desktop is needed
for the swapchain). It writes `C:\lyon\d3dtest.txt`, and its exit code is
the number of failures. For each API it checks:

- the device and its caps;
- a 256x256 gradient, read back and checked pixel by pixel;
- 4096 instanced quads, read back;
- a 1M-element compute shader, read back;
- a 1280x720 flip-model swapchain at vsync for 4 s;
- 3000 offscreen frames of the quads, then the read-back corner;
- GPU timestamps around 400 compute dispatches: they must not measure
  longer than the wall time around them (and, for D3D12, the reported
  frequency must match the clock calibration's rate).

Results on 2026-12-21 (RX 6600 XT, guest at 120 Hz), all passing:

| | D3D11 | D3D12 |
|---|---|---|
| Adapter | Red Hat VirtIO GPU 3D controller, 8 GiB | same |
| Level | feature level 11_1 | feature level 12_1, shader model 5.1, binding tier 3, tiled tier 2 |
| At vsync | 120.9 frames/s, 8.28 ± 0.64 ms, 0 of 483 frames late | 120.9 frames/s, 8.28 ± 0.64 ms, 0 of 483 late |
| Offscreen | about 36,700 frames/s | about 28,900 frames/s |

**What D3D12 calls cost the guest.** `tests/guest/d3d12cost` times each
kind of call (wall and thread CPU, microseconds a call), and
`tests/guest/stacksample` (C#, built in the guest with the .NET Framework's
`csc`) samples a process's busiest threads every 2 ms through dbghelp, so a
thread blocked on the host shows under the call that blocked. On the host,
`tests/host/thread-sample/run.sh PID npt-ring SECONDS` samples a render
server's busiest ring thread the same way (`perf_event_open` on its CPU
time, user space only, and the code addresses on its stack, so callers show
through vkd3d-proton's frame-pointer-less code) without stopping it, and
names the functions; given a function and a few callers, it splits that
function's samples by the innermost caller. Recorded
calls are buffered in the UMD (about 20 ns each) and encoded at
`ExecuteCommandLists` (about 14 ns a call). What costs is a call that waits
for a reply: the UMD spins 256 `SwitchToThread` calls (about 45 us), then
sleeps 1 ms at a time. virglrenderer patch 0004 keeps the host's ring
thread polling closely for 2 ms after its last command (`NPT_RING_HOT_US`,
0 for the old relax), so replies land inside the spin; a guest call more
than its ring's idle timeout (1 ms, set by the guest) after its previous one
also rings a doorbell through virtio.

**Command lists are created closed.** The guest's D3D12 runtime creates
every command list closed and Resets it onto the application's allocator
itself, so the UMD passes the host's `CreateCommandList` a private allocator
and Closes the list at once. That allocator is never Reset: in vkd3d-proton
each list left it an empty command buffer, about 110 KiB of VRAM, for as
long as the program ran. virglrenderer patch 0005 (`npt_lazy_list.c`)
creates the list with `CreateCommandList1`, closed and without an
allocator, and keeps the Reset pending: a Close as the next call leaves the
list as it is, while any other command on it, `ExecuteCommandLists`, or the
release of one of its ids runs the Reset first, so the backend sees the
calls it would have. `NPT_LAZY_LISTS=0` turns it off.

**What the ring head means to the guest.** The host publishes a ring's head
after each command it runs, and the UMD (`neptune_umd.dll`, disassembled)
reads it as "everything before here has run and its memory is free". It
waits on it for every call that wants a reply (`0x180007a10`, 478 call
sites: the reply is read once the head passes the command; 256
SwitchToThread, then high-resolution timer sleeps of at least 1 ms), for
ring space, before reusing its side buffer, before reusing a pooled shmem
block (`0x180003a70`), and in two per-slot waits (`0x18000d480`). The side
buffer: a ring write longer than a sixteenth of the ring is copied into a
shmem blob (1 MiB, doubling as needed) and only `EXECUTE_CMD_STREAM`
(`0x30003`) goes on the ring. Other ring threads read the head the same way
(`npt_ring_wait_peer_seqno`). So the host can't answer a call before the
commands ahead of it have run without copying everything they point at.
FSR sends almost nothing through the side buffer: its commands come on the
ring itself. Publishing the head after every command, with the full fence
the peer-wait pairing needs, was over a third of the ring thread's cycles
under FSR, so virglrenderer patch 0006 publishes it after a command that
wants a reply, at the end of each read, every `NPT_RING_PUBLISH_BYTES`
(16 KiB, at most a quarter of the ring; 0 = after every command), and after
every command while a peer-ring wait, a watch or a `wait_ring` waiter is
registered.

**A ring executor (`NPT_RING_EXECUTOR=1`, off by default).** virglrenderer
patch 0007 (`npt_ring_exec.c`) gives each ring a second thread. The decode
thread sorts each command: a reply-less command of a D3D12 interface
(except `ID3D12Resource`, whose Map and subresource calls touch shared
memory) and every `COM_RELEASE` are copied to the executor's queue, and the
head may pass them at once; `SET_REPLY_STREAM`, `COM_QUERY_INTERFACE` and
`ID3D12Device::CreateCommandList` run on the decode thread at once, ahead
of the queue, if nothing in it can matter to them; anything else waits
until the executor has run everything queued and then runs as before.
`CreateCommandList` runs ahead only when the lazy path (0005) will park the
list closed (not a bundle, table not near full) and its device, allocator
and initial state already exist and its new id is free. `QueryInterface`
runs ahead only when its source exists, its new id is free and no id of
the source's COM identity, whose canonical answer it might name, has a
`COM_RELEASE` queued (the executor counts queued releases per id). Since
the head now says only what has been read, a done position that moves in
ring order as commands finish (`npt_ring_load_done`) is what peer-ring
waits, deferred-release watches and `WAIT_RING_SEQNO` wait for; a list
created ahead stays out of the materialize-all in `ExecuteCommandLists`
until its ring's done position passes its creation. The executor never
writes replies (its encoder has no stream). A ring thread drains its
executor before it exits. `NPT_RING_EXEC_STATS=1` logs once a second how
commands were sorted, why any could not run ahead, and how long the decode
thread waited on the executor. Under FSR it takes the render thread's
recording from 10.7 to 2.8 ms a frame without changing the frame rate,
which frame generation's fence round trip now holds (see the roadmap).

Patch 0009 adds workers behind `NPT_RING_EXEC_WORKERS=N` (off by default:
slower under FSR, see the roadmap). The executor then reads in order and
hands each command list's commands to the worker of its allocator,
assigned round-robin on first sight, which also runs the allocator's
`Reset`, so that recordings on one allocator keep their order. A list is
bound at its `Reset`, by the allocator it is parked on (at its first
command of any interface, or before an `ExecuteCommandLists`, which Resets
every parked list), or by the record a list created open leaves with the
lazy path (`npt_lazy_list_take_open`, by identity, so a list at a freed
one's address doesn't inherit its worker); a release keeps the binding,
since a guest id can hold several references, and runs on the list's
worker after its commands. Object creation and queue and fence
Signal/Wait run on the executor at once (unless a release that could free
a reusable id is still on a worker); `ExecuteCommandLists`, descriptor
writes (lists read RTV, DSV and clear-UAV descriptors as they record) and
everything else wait for every worker first. The done position is held
back until the workers have run everything before it.

Patch 0010 has the executor publish its done position as the decode loop
publishes the head: when its queue runs empty, every `publish_bytes`,
after every command while a peer-ring wait, a watch or a `wait_ring`
waiter is registered, and before an `ExecuteCommandLists`.

**D3D12 timestamps run at the guest's frequency.** The guest's D3D12 runtime
takes `GetTimestampFrequency` and `GetClockCalibration` from viogpu3d's
`DxgkDdiCalibrateGpuClock`, which reports Windows' performance counter
(10 MHz) as the GPU clock, but the timestamp values come from the host GPU,
which counts at 100 MHz on RDNA. That made every D3D12 GPU timing 10 times
too long. vkd3d-proton patch 0002 reports `VKD3D_TIMESTAMP_FREQUENCY`
instead and converts the values to it: on the GPU after `ResolveQueryData`,
on the CPU for CPU-resolve heaps, and in `GetClockCalibration`. lyon-ctl
sets it to 10 MHz. QPC has run at 10 MHz since Windows 10 1607, and the VM
has no HPET that could change it. D3D11 needs nothing: DXVK answers its
disjoint query with the frequency it measures in.

**Shader model 6 (DXIL) is a per-VM setting, on for new VMs.** The UMD
offers SM 6.x only when the host's capset sets
`VIRGL_RENDERER_CAPSET_NEPTUNE_CAP_DXIL`. virglrenderer leaves it clear on
Linux on purpose (`npt_renderer.c`: DXIL is claimed only for a backend the
UMD's DXIL path is validated on, "which no Linux backend is"), even though
vkd3d-proton itself enables SM 6.8 on the RX 6600. Without it, D3D12 games
that need SM 6 (most recent ones) won't start; D3D11 games aren't affected.
The renderer's only override, `NPT_CAPSET_CAPS`, replaces the whole capset
word, the probed D3D12 bit included. lyon's patch 0003 adds
`NPT_CAPSET_DXIL`, which sets (1) or clears (0) the DXIL bit alone on the
word the renderer works out; `NPT_CAPSET_CAPS` still wins when set.
lyon-ctl passes `NPT_CAPSET_DXIL` from the VM's `gpu.dxil` (`set --dxil`, the
edit form's "D3D12 shader model 6"). New VMs get it on. A `vm.toml` from
before the setting reads as off, as those VMs ran. The history below is how
the bit got validated.

Tried on 2026-12-21 with `NPT_CAPSET_CAPS=193` (the default word `0x81` plus
the DXIL bit, 6):

- The UMD then reports SM 6.6, and every `lyon-d3dtest` D3D12 check still
  passes (its shaders are DXBC).
- Godot 4.8's D3D12 renderer gets past its SM 6 check, then its render
  server dies of SIGSEGV in RADV while vkd3d-proton builds a compute
  pipeline. Each process holds one guest context, so only the game's
  context is lost; the desktop goes on.
- **The cause** is vkd3d-proton's DXIL translator, dxil-spirv (at 7ecda135,
  2026-06-29). Godot makes its DXIL with Mesa's NIR-to-DXIL, and dxil-spirv
  turns 2 of its 177 shaders, both variants of `SdfgiDirectLightShaderRD`,
  into SPIR-V with unstructured control flow. `spirv-val` rejects them ("a
  block exits the selection … but not via a structured exit"). RADV's
  compiler returns NULL on them and RADV writes through it.
- **How it was found:** Godot keeps its compiled DXIL in its shader cache
  (zstd frames in `*.d3d12.cache`, each compute shader followed by its root
  signature). `tests/host/d3d12-pso/run.sh CACHE_DIR` builds each compute
  pipeline through the same `libvkd3d-proton-d3d12.so`, one process per
  shader. It crashes on exactly
  those two, and dxil-spirv's own converter with `spirv-val` flags exactly
  those two.

**Upstream dxil-spirv fixes it** (tried 2026-12-21 at 5544e408, 2026-12-11,
311 commits later, with a rewritten structurizer):

- **Shaders:** all 177 of Godot's shaders convert to SPIR-V that `spirv-val`
  accepts, the two above included.
- **API:** its C API only grew (minor version 72 → 80), so osy's
  vkd3d-proton (074694ea) builds against it unchanged.
- **Pipelines:** with that build, all 111 compute pipelines build on RADV,
  one per process and again 8 at a time as Neptune's workers do.
- **In the guest** (installed by `install-host.sh`, which now pins
  dxil-spirv at 5544e408), with `NPT_CAPSET_CAPS=193`:
  - `lyon-d3dtest`: all 20 checks pass, SM 6.6.
  - Godot 4.8's GI demo on D3D12 runs at 120 fps through all four GI
    modes, SDFGI included, and no render server dies.
  - Each mode's frame matches Vulkan's: 0.01 mean difference per channel,
    no pixel off by more than 16.
  - `tests/host/d3d12-pso` builds all 111 compute pipelines.
- **Still seen:** "host refuses a ROW_MAJOR texture on a CPU-visible heap",
  and "shared texture: unmapped DXGI format 39/60, assuming BGRA8"
  (R32_TYPELESS, R8_TYPELESS). Both are harmless: the first is the UMD's
  test for UMA, which a discrete GPU rightly fails, and the second labels
  a texture that is never shown (see the roadmap).

After that, more D3D12 programs ran with the bit (Godot's demos, Wicked
Engine after vkd3d-proton patch 0001; see the roadmap), so lyon-ctl now sets
it for new VMs.

**Microsoft's D3D12 runtime sits in front of vkd3d-proton.** In the guest,
a D3D12 program calls Microsoft's runtime, which calls the UMD through the
driver interface, and the UMD forwards to vkd3d-proton on the host. Under
Proton the program calls vkd3d-proton directly. So here the runtime
validates every call against the capabilities the UMD reports, mostly
copied from vkd3d-proton, and fails command lists that Proton would run.
- **Example:** vkd3d-proton reports programmable sample positions tier 0,
  since `SetSamplePositions` is a stub there. The runtime then rejects
  render pass resolves with a source rectangle, and Wicked Engine's MSAA
  passes failed at Close (E_FAIL), then lost the device.
- **Fix:** lyon's vkd3d-proton patch 0001 reports tier 1; the resolves
  themselves were already implemented.
- **Shared resources:** UTM's UMD doesn't implement the D3D12
  `OpenHeapAndResource` DDI, so a D3D12 device can't open a texture shared
  by another device (D3D11 or D3D12). Chromium's WebGPU canvas does that
  and loses its device; D3D11-to-D3D11 sharing works.
- **Finding such cases:** Windows' Graphics Tools (`DISM /Online
  /Add-Capability /CapabilityName:Tools.Graphics.DirectX~~~~0.0.1.0`) add
  the D3D12 debug layer, which names the rejected call. The UMD's own
  diagnostics go to `OutputDebugString`; `tests/guest/odscap` writes them
  to a file.

Two host faults turned up on the way, and both are fixed:

- **A leak in QEMU's D-Bus display.** Each viewer that went away stayed
  registered: QEMU kept sending it every frame, and each send failed with
  "Failed to call update: The connection is closed" (fixed by a lyon
  patch on QEMU 10, upstream since QEMU 11).
  Two references held it: one leaked at every memory scanout, and a cycle
  through the connection's message filter.
- **Log noise from DXVK.** It logged "Cannot relocate image" for every copy
  on a shared image (DXVK patch 0001).

DXVK and vkd3d-proton now log only to stderr, which lands in `qemu.log`. Each
render server used to reopen and truncate the same log file.

**Frame latency (virglrenderer patch 0002).** The host answers a context's
command submits at once, before the GPU has run them, so DXGI's frame
latency in the guest never holds a game back. Windowed, DWM paces it. In
exclusive fullscreen nothing does: a game faster than the host GPU queues
frames until the host library's limits stop it. Unigine Superposition at
1080p High ran about 1.3 s ahead of the RX 6600. Its present fences then
retired in bursts of about 120 (the bursts were a DXVK bug, see below), and
viogpu3d, which scans a flip out only once its fence retires (else after a
1 s deadline), showed 3 frames/s while the game rendered about 100.

Neptune now counts each context's event-ring fences that are paired with an
arm and not yet retired: guest waits on GPU work, about one per frame.
Before decoding the next `ARM_EVENT_FENCE`, the ring thread waits while 3
are in flight (DXGI's default; `NPT_MAX_FRAME_LATENCY` sets it, 0 turns it
off). D3D12 gate waits don't count, since their value may come from
commands still to be decoded. One wait gives up after 100 ms and keeps the
shared-memory feedback moving meanwhile.

The same fullscreen run, before and after (2026-12-21):

| | before | after |
|---|---|---|
| Present-fence latency | 0.6 s median, 1.3 s max, in bursts | 20.5 ms median, 47 ms p95, 67 ms max |
| Flips scanned out | 3/s, in bursts | 30/s, 30 ± 5 ms apart |
| Host GPU | 99% busy | 99% busy |

Windowed (49–53 frames/s, gaps 20 ± 1 ms) and vkQuake (120 frames/s) are
unchanged.

**Present events in value order (DXVK patch 0002).** The bursts had a second
cause, which the limit only shrank to bursts of three: the game still
rendered 87–100 fps, but its present fences retired three at a time every
30 ms, and viogpu3d showed the newest of each three (33 frames/s). Each
present arms an event with `ID3D11Fence::SetEventOnCompletion` on that
frame's fence value. DXVK's `DxvkFence` keeps those events in a
`std::priority_queue` ordered by `operator<`, which is a max-heap. Its
waiter fires events while the top one's value has been reached, so every
event waited for the highest value queued, then all fired at once. With
about 120 frames queued that was the 1.3 s burst; with 3 it was groups of
three. Traced on the RX 6600: DXVK saw frame N complete on time, but its
event fired 20, 10 and 0 ms late for the three frames of each group. Patch
0002 makes the queue a min-heap.

The same fullscreen run with both patches (2026-12-21):

| | limit only | limit and DXVK 0002 |
|---|---|---|
| Present fences | 3 at a time, every 30 ms | one every 10.0 ms, none closer than 1 ms |
| Present-fence latency | 27 ms median | 24.7 ms median, 25.8 ms p95, 26.4 ms max |
| Frames in the window | 33/s, 30 ms apart | 92–107/s, 9.3–10.9 ms apart (± 0.15–0.9) |

Windowed (49–54 frames/s) and vkQuake (120 frames/s) are unchanged.

About 25 ms from submit to retire is two and a half frames of 10 ms. The
guest's own DXGI frame latency (3) sets that queue, not Neptune's limit: at
`NPT_MAX_FRAME_LATENCY=2` the same run gave 96–107 frames/s and 24.9 ms
median (26.6 p95), and windowed slipped to 48.5–51.3 frames/s. The default
stays 3. Neptune's limit is the backstop for a guest whose own limit
doesn't hold the game back.

How it was found, for next time: the layer below with `LYON_VK_TRACE_DIR`
showed no submission waited on a value not yet submitted, and that DXVK's
fence waiter saw each frame's value on time. QEMU's
`virtio_gpu_fence_ctrl`/`_resp` trace events, set on over QMP while the
game ran, showed the guest's present fences retiring in threes. A Neptune
build that logs each event-path step showed the order per frame: Signal,
ARM, pairing, then `SetEventOnCompletion` with that frame's value.

**Guest GPU priority (`host/vk-priority`).** An implicit Vulkan layer,
`VK_LAYER_LYON_low_priority`, gives every queue of every device the render
servers create `VK_QUEUE_GLOBAL_PRIORITY_LOW` (a queue the program gave a
priority keeps it; a refusal falls back to the request as made;
`LYON_VK_PRIORITY_DISABLE=1` turns it off). lyon-ctl puts its folder in
QEMU's `VK_ADD_IMPLICIT_LAYER_PATH`, so only the render servers load it:
lyon-view, reims and the rest of the desktop keep normal priority, and
lowering a context needs no privilege where raising lyon-view would need
`CAP_SYS_NICE`. With a game keeping the RX 6600 busy, a 1920×1080 copy from
a normal-priority process takes 3.2 ms on the graphics queue (9.3 at most;
0.25 ms on a compute queue), because amdgpu doesn't interrupt the job
running on the ring. Priority only reorders jobs waiting for the ring, so in
the fullscreen case above it changed nothing measurable.

`LYON_VK_TRACE_DIR=DIR` in a VM's environment (`lyon-ctl set NAME --env`)
makes the layer log each render server's queue submissions with their
semaphore waits and signals, host signals and waits, and fence waits to
`DIR/PID-THREAD.log`, in CLOCK_MONOTONIC microseconds. It marks a wait on a
timeline value nothing has been submitted to signal yet (`WBS`), which
turns Mesa's threaded submit on. Each process's log stops at
`LYON_VK_TRACE_MAX_MB` (256).

## Vulkan (Venus)

The guest driver ships Mesa's Venus as `vulkan_virtio.dll` and registers it
on the adapter (`VulkanDriverName`). Windows' own `vulkan-1.dll` loads it.
The device is "Virtio-GPU Venus (AMD Radeon RX 6600 XT (RADV NAVI23))",
Vulkan 1.4, with 171 extensions. Among them are graphics pipeline libraries,
robustness2, mesh shaders and ray tracing; `present_wait`, descriptor
buffers and shader objects are missing.

`tests/guest/vktest/lyon-vktest.c` checks:

- fences;
- that every host-visible memory type is coherent both ways;
- drawing, instancing and compute, read back;
- a FIFO swapchain;
- offscreen throughput.

Every GPU wait in it has a 5 s timeout. It reads two switches from its
environment: `LYON_TIMER_1MS` (see below) and `VN_DEBUG`/`VN_PERF`, which it
passes on to Venus.

**The guest maps all host memory cached.** viogpu3d maps every blob it
maps for the guest as cached, and ignores the `map_info` QEMU returns. On an
AMD host, KVM lets the guest's choice stand. Memory the host maps
write-combined is system memory the GPU writes past the CPU caches, so in
the guest it is coherent in neither direction:

- the guest keeps reading a stale cached copy of what the GPU wrote;
- the guest's own writes stay in its cache, unseen by the GPU.

Venus keeps its fence feedback in the first coherent type, which on RADV is
that memory. So, before the fix:

- fences never signalled;
- the first real draw hung;
- every upload through that type was lost.

lyon-ctl starts QEMU with `VKR_DEBUG=cached_maps`
(`patches/virglrenderer/0001`). That stops offering uncached system memory
as host visible whenever a cached coherent type exists. Device memory (the
GPU's BAR) is uncached by the host's MTRRs, so it stays.

Results on 2026-12-21, all passing:

| | default timer (15.6 ms) | with `timeBeginPeriod(1)` |
|---|---|---|
| A fence-only submission | 16 ms | 1.5 ms |
| 1280x720 window, FIFO | 63 frames/s (15.9 ms) | 497 frames/s |
| Offscreen, 4096 quads | 127 frames/s | 1003 frames/s |

The right-hand column is now every program's: lyon-agent holds the timer at
1 ms for the whole guest (below). With it, the test asked for nothing and
got 2.0 ms per fence-only submission, 495 frames/s in the window and
1003 frames/s offscreen.

**Two limits of the guest driver remain:**

- **Each wait sleeps a whole timer tick.** Venus waits by sleeping, and on
  Windows a sleep lasts one tick: 15.6 ms unless the program raises the
  timer resolution, which most games do. The driver offers no setting for
  this, so lyon-agent holds the guest's timer at 1 ms (below). Each wait
  still costs about a millisecond.
- **FIFO doesn't wait for vertical blank.** Its window code copies each
  frame into the window at once (497 frames/s above). The compositor shows
  the window, so it doesn't tear, but an app's vsync doesn't cap its frame
  rate, and its frames reach the screen unevenly. lyon paces it (below).

D3D apps don't go through Venus and aren't affected.

**FIFO pacing (`guest/vk-pacing`).** `VK_LAYER_LYON_fifo_pacing` is an
implicit Vulkan layer in Windows. For a swapchain created FIFO or
FIFO_RELAXED, it holds each `vkQueuePresentKHR` until at least one vertical
blank of the window's monitor has passed since that swapchain's previous
present. An app faster than the refresh rate then presents once per
refresh, just after the vertical blank. A slower one is never held: it
isn't halved to 60 the way double-buffered vsync would. The present goes to
Venus at once after the wait, so at most one frame waits, less latency than
a real FIFO queue of 2–3 images. MAILBOX and IMMEDIATE swapchains are left
alone.

- **Vertical blanks:** they come from `D3DKMTWaitForVerticalBlankEvent`
  (what DXGI's `WaitForVBlank` uses), on viogpu3d's vsync at the host's
  refresh rate. One thread per monitor waits for them, kept while a FIFO
  swapchain is on that monitor.
- **Failures:** if the adapter can't be opened or a wait fails, presents
  pass through, and no wait lasts over 100 ms.
- **Switches:** `LYON_FIFO_PACING_DISABLE=1` turns it off for a program.
  `LYON_FIFO_PACING_LOG=FILE` appends what it does to `FILE`.
- **Build:** a 10 KB DLL with no C runtime, built on the host with clang and
  lld-link (`scripts/build-guest-tests.sh`, called by `install-host.sh` into
  `host/share/guest/vk-pacing`).
- **Install:** it goes under `C:\Program Files\lyon\vk-pacing`, which only
  administrators can write, since every Vulkan program loads it. It is
  registered under `HKLM\SOFTWARE\Khronos\Vulkan\ImplicitLayers`. First
  logon installs it from the setup media; `lyon-ctl guest-tools` installs or
  updates it in a running guest. Its `install.ps1 -Remove` takes it away.

Measured on 2026-12-21, 120 Hz:

| | without | with the layer |
|---|---|---|
| `lyon-vktest`, FIFO window | 498.66 frames/s, 2.01 ms ± 0.29 | 120.10 frames/s, 8.33 ms ± 0.46 |
| Godot 4.8 (Vulkan), the game's rate | 211–229 fps | 120 fps |
| Godot, frame gaps in the window | 8.34 ms ± 1.47 (2.80–16.25) | 8.33–8.36 ms ± 0.55–0.92 |
| vkQuake, frame gaps in the window | 8.33 ms ± 1.2–2.7, 98 ms at most | 8.33 ms ± 0.26–0.58, 16.7 ms at most |

vkQuake already ran at 120 frames/s with its own frame cap. Pacing evened
it out and removed the hitches at the start of its demo (see Games).


## OpenGL

The guest driver has no OpenGL driver (`OpenGLDriverName` is empty), so
Windows answers OpenGL with its own 1.1 software renderer, and programs that
need more refuse to start (FurMark: "requires an OpenGL 2.0 compliant
graphics controller"). Windows then installs Microsoft's "OpenCL, OpenGL, and
Vulkan Compatibility Pack" (`Microsoft.D3DMappingLayers`) from the Store by
itself, on a Windows with the Store, and the next start of the program gets
OpenGL on D3D12 (Mesa's d3d12 driver, through Neptune). Measured 2026-12-25
in win11-canary with a test program, 32- and 64-bit:

| | OpenGL | heavy shader, 1280x720 | correct |
|---|---|---|---|
| Compatibility Pack (D3D12) | 4.2 compatibility, 4.1 core contexts | 1279 frames/s, 1402 draws/s without presents | yes |
| Mesa 26.3.3 Zink on Venus, app-local `opengl32.dll` | 4.6 | 63 frames/s, 500 draws/s without presents | yes |
| Mesa llvmpipe (CPU) | 4.6 | 19 frames/s | yes |

Zink's numbers stop at about 63 waits a second: each present and each
`glFinish` takes about 16 ms, the length of Windows' default timer tick, so a
wait in Zink or Venus likely sleeps in whole ticks.

The pack also brings **Dozen**, Mesa's Vulkan on D3D12, as a packaged Vulkan
driver, and Windows' Vulkan loader (1.3.301) lists it first: device 0 becomes
"Microsoft Direct3D12 (Red Hat VirtIO GPU 3D controller)", then Dozen on the
Basic Render Driver, then Venus. Programs that take the first GPU get Dozen
(Vulkan 1.2; lyon-vktest lost the device on its first submission, 8 FAIL).
`VK_LOADER_DRIVERS_DISABLE=*dzn*` hides Dozen from the loader: Venus is
device 0 again and lyon-vktest passes 25 of 25. It hides Dozen from Zink too,
which otherwise takes Dozen and finds no pixel format. `guest/vk-drivers` sets it
machine-wide, at first logon for new VMs and by `lyon-ctl guest-tools` for
older ones; programs started after that see Venus first (checked in
win11-canary: lyon-vktest 25 of 25, the pack's OpenGL unchanged).
## 120 Hz

viogpu3d derives its vsync period from the refresh rate in the EDID that
virtio-gpu reports (`viogpu_vidpn.cpp`, `m_EdidRefresh`; 60 Hz fallback).
UTM's QEMU patch "virtio-gpu: add a refresh_rate property" sets it, and DWM
composes at that rate.

The rate follows the host's screen. With `refresh = auto` (the default;
`lyon-ctl set --refresh auto|HZ`), `lyon-ctl start` asks `lyon-view --probe`
for the current mode of the screen SDL opens windows on (SDL's primary
display; 120.000 Hz here) and passes it to QEMU as `refresh_rate`, 60 Hz if
there is no screen to ask. The rate a start used is kept in the VM's
runtime folder (`refresh_mhz`), shown by `lyon-ctl status` and passed to
lyon-view (`--guest-refresh`).

After that, lyon-view follows the screen its window is on (`--follow-refresh`,
which lyon-ctl passes with `auto`). On `SDL_EVENT_WINDOW_DISPLAY_CHANGED` or
`SDL_EVENT_DISPLAY_CURRENT_MODE_CHANGED`, a screen of another rate is offered
to QEMU at once, and written to `refresh_mhz`. Every mode offer goes through
QEMU 11's `org.qemu.Display1.UIInfo.Apply`, which changes only the keys it
is given and takes `refresh_rate`; the older `Console.SetUIInfo` sets the
rate to none at each resize, which virtio-gpu takes as the start's.
virtio-gpu builds the EDID from that rate and keeps it across guest resets
(`req_state`).

Windows takes the new rate at its next start, not at once. viogpu3d reads
the EDID only when its driver starts (`VioGpuVidPN::Start` → `GetModeList` →
`ProcessEdid`); on a display event it re-reads only the resolution
(`ConfigChanged` → `GetDisplayInfo`). Changing that needs a rebuilt, so
unsigned, driver. Restarting just the display device in Windows does take
the rate: tried 2026-12-22 with `pnputil /restart-device`, 120 → 60 → 120 Hz
in 1.8 s each. But UTM's D3D user-mode driver (`neptune_umd.dll`) faults when
its device goes away (access violation at the same offset in each process).
Explorer, the Start menu, Search and the shell host crashed at once, and DWM
crashed 40–60 s later. Windows restarted them all; Notepad and Edge
survived. Since that can lose work without a prompt, lyon has no command for
it: a Windows restart is the clean way to take the new rate. lyon-view's log
says when it has offered one.

## The window (lyon-view)

```
QEMU -display dbus,p2p=on,gl=on
  │  QMP getfd + add_client (lyon-ctl): a socket pair, one end to QEMU
  ▼
lyon-view (crates/lyon-view): D-Bus client of org.qemu.Display1 on that end;
  registers a listener (second socket pair) that QEMU calls for every
  ScanoutDMABUF / UpdateDMABUF / Scanout / Update / cursor change
  │  dmabuf → VkImage (VK_EXT_image_drm_format_modifier, imported once per
  │  buffer, known by inode), one vkCmdBlitImage into a MAILBOX swapchain
  ▼
SDL3 window on KWin/Wayland: windowed or borderless full screen
```

- **No timer between the guest and the screen.** QEMU's D-Bus listener sends
  `UpdateDMABUF` when virtio-gpu flushes the scanout, and holds the guest's
  next frame until the call returns. lyon-view blits the frame into a
  swapchain image, presents it (MAILBOX: no tearing, the newest frame at the
  next vblank) and replies once the blit is submitted, with up to 3 blits in
  flight. The guest's buffer is shared with implicit sync, so the kernel
  holds a later GPU write of it until the blit has read it. Measured on the
  RX 6600 at 1920×1080 with an animation in the guest: 120.0 frames/s, frame
  gaps 8.33 ms ± 0.24 (7.70–8.91 ms).

  Until 2026-12-21 the reply waited for the blit's fence. With a game in
  exclusive fullscreen, the guest's buffer belongs to the game's render
  server and carries the fences of every job it runs, so the blit waited
  for the game's job in flight: 8–10 ms a frame (20 ms at most), all of it
  holding the guest's next flip. Now a draw takes about 0.1 ms everywhere
  (it was 0.26 ms windowed and 1.1 ms in vkQuake). QEMU's 2D surface (host
  memory) still waits for its blit, and so does `LYON_VIEW_IMPLICIT_SYNC=1`,
  which also makes the blit wait on the buffer's sync file (off by default:
  viogpu3d scans a frame out only once its present fence has retired, and
  the kernel's implicit sync covers the rest).
- **The guest takes the window's size.** The window's pixels are offered with
  `Console.SetUIInfo` (millimetres at 96 dpi per 100% of the host's scale,
  so Windows picks the host's scaling); viogpu3d puts them in its custom
  mode and its `vgpusrv`/`viogpuap` agent applies them. An offer made while
  Windows boots reaches no agent, so lyon-view offers again for up to a
  minute after the guest's driver takes the scanout, until the guest's mode
  is the window's. QEMU passes an offer on only if it differs from the last,
  so repeats alternate the width in millimetres by one. A mode the guest
  picks later is drawn scaled into the window, between black bars.
- **The boot's screens** (firmware, Windows' spinner, QEMU's placeholder) are
  2D console surfaces. On a GL display QEMU exports those as GL textures
  without a DRM modifier, whose tiled layout Vulkan cannot import; lyon's
  patch 0016 sends them as memory (`Scanout`/`Update`) to a listener that
  names `org.lyonvgpu.Display1.Listener.MemorySurfaces` in its `Interfaces`.
  virglrenderer's own GL-backed scanouts (Windows' boot spinner, about a
  second) also export without a modifier (radeonsi's DCC layout). Patch
  0018 copies such a scanout into a linear GBM buffer and sends that,
  copying again at each update, and frees it at the guest's next dmabuf
  scanout. Only textures are kept between calls, since all of QEMU's GL
  contexts share them; the framebuffers of a copy are made for it.
  lyon-view still keeps the previous frame for a scanout without a modifier
  (from a QEMU without the patch).
- **Flips.** virtio-gpu scans the new buffer out and then releases the old
  one. QEMU 10's D-Bus listener answered every release with `Disable`,
  which blanked the client at each flip; QEMU 11 disables only when the
  buffer scanned out is released.
- **Blob scanouts** (the desktop's) are marked linear, which they are: the
  guest lays the image out in plain memory by offset and stride. QEMU 10.1
  and later mark them `DRM_FORMAT_MOD_INVALID`, which a Vulkan client cannot
  import; patch 0015 puts back the linear modifier.
- **Orientation**: QEMU's `y0_top` is GL's; `false` (virtio-gpu's guest
  buffers) is a buffer whose first row is the picture's top, drawn as is.
- **Input**: keys by position (SDL scancodes, USB usages, to QEMU's qnum
  codes, table generated from QEMU's keycodemapdb). A held key repeats at
  the host's rate: the guest's keyboard is QEMU's PS/2 one, which (unlike a
  real one) doesn't repeat by itself, so the host's repeats go on as
  presses of the key still down, as QEMU's own windows send them. Then
  every key and button let go when the window loses the keyboard. The
  keyboard grab (KWin's shortcuts inhibitor) holds while the window has the
  keyboard, so Alt+Tab, Super and the like reach Windows; Ctrl+Alt+Super
  gives them back until the window next gains the keyboard, and
  Ctrl+Alt+Super+F toggles borderless. The pointer is absolute
  (`Mouse.SetAbsPosition` to QEMU's usb-tablet), mapped through the image's
  place in the window. viogpu3d draws its cursor into the frame and tells
  QEMU it has none (`MouseSet` off), so the host's cursor hides over the
  window and only the guest's shows.
- **Caps Lock and Num Lock** follow the host's keyboard, whose LEDs are
  what the user sees. They part when a lock key is pressed while another
  window has the keyboard, and when Windows sets its own at boot or logon.
  Shortly after the window gains the keyboard and every second while it has
  it, lyon-view compares SDL's modifier state with the guest keyboard's LEDs
  (QEMU's `Keyboard.Modifiers`) and presses the lock key in the guest where
  they differ. It acts only when two comparisons 300 ms apart see the same
  difference with no key in between and none held, so a lock key pressed in
  the window, which the guest's LEDs follow milliseconds later, is not
  pressed twice. Scroll Lock is left alone.
- **Games get the mouse.** An absolute pointer is useless to a game that
  hides the cursor and turns the mouse's motion into a camera: it needs
  unbounded relative motion. Hosts usually learn of it from the guest's
  hardware cursor going away, but viogpu3d has none (its pointer caps are
  commented out), so nothing outside Windows sees the cursor hide. These
  pieces stand in:
  - **lyon-agent** (below) reads `GetCursorInfo` and `GetClipCursor` every
    8 ms and sends `pointer hidden=… clipped=… recentre=… x=… y=…` at each change, and
    every second.
  - The VM has a `usb-mouse`
    beside the `usb-tablet`. QEMU refused `Mouse.RelMotion` while the
    console's pointer is absolute and `Mouse.SetAbsPosition` while it is
    relative, and the console's pointer is whichever device the guest
    polled last, so it flips between the two at boots (with the mouse
    current, every absolute position was dropped and Windows' cursor stayed
    put). Patch 0017 lets both through, each to the first device that takes
    its kind, as QEMU routes `input-send-event` already.
  - lyon-view: while the guest says hidden, the window has the keyboard and
    the host pointer is over it, the window's pointer is locked
    (`SDL_SetWindowRelativeMouseMode`: Wayland's pointer-constraints and
    relative-pointer, unaccelerated) and its motion goes to the guest's
    mouse, whole pixels at a time, fractions kept. When the cursor shows
    again, the host pointer is put where the guest's cursor is and the
    tablet goes on from there. Ctrl+Alt+Super takes the mouse back until a
    click in the window or the window gains the keyboard again.
  - **Games that recentre a visible cursor.** Some games read where the
    cursor went at each frame and put it back in the middle
    (`GetCursorPos`/`SetCursorPos`), with the cursor showing or given a
    blank image. Nothing hides, and an absolute pointer makes them spin.
    Each tablet position counts in full from the middle, so moving the
    pointer right and then back turns the camera right both times
    (`tests/guest/pointer/recentre.cs`: +200 px then −200 px of tablet
    motion turned it +1390 and then +1400 more; relative motion turns it
    +339 and back, Windows' pointer acceleration included). lyon-agent
    reads the mouse's raw input in the background (a message-only window
    with `RIDEV_INPUTSINK`, on its own thread: unlike a low-level hook,
    Windows never waits for it). Each tablet report says where it put the
    cursor. When the 8 ms poll finds the cursor 4 px or more from the last
    report's target, something pulled it. Four pulls to the same point
    (within 2 px) inside 400 ms make `recentre=1`, which locks the pointer
    as `hidden` does. It ends when the cursor stays off that point for
    150 ms (the game stopped recentring) or the foreground window changes.
    Checked with `tests/guest/pointer/watch.cs`, the detection on its own:
    on after the fourth pull (130 ms into the motion), with the cursor
    visible or blank. It stayed on through relative motion, went off when
    the program closed, and free tablet motion over the desktop never set
    it.
  - **No jump as capture starts** (off by default since 2026-12-23:
    `LYON_VIEW_PULLED_STEPS=1` in lyon-view's environment turns it on). With
    a real mouse on the desktop, the cursor still ran ahead and snapped back
    now and then after the fixes below, and never with it off, so lyon-view ignores
    `pulled` until the cause is found; its log's `mouse:` lines (always
    on) record every change of the guest cursor's state and of the
    mouse's mode, with the time since the window opened. Until the fourth pull the game saw
    tablet positions, each counted whole from its centre: a one-second
    drag starting 200 px off the centre turned the test program 1565–3750
    px instead of ~420. So the first pull already makes lyon-agent say
    `pulled=1`, and so does the cursor moving with no input at all (a game
    putting it in the middle as it starts; confirmed at the next poll, and
    not when a tablet report turns up for it). lyon-view then sends the
    mouse's motion as relative steps with the pointer still free, and
    those count as pulls too when the cursor is found exactly back on the
    point. It ends as `recentre` does (off the point for 150 ms, another
    window in front) or when `recentre` locks. Measured with a stand-in
    for lyon-view on QMP (`tests/guest/pointer/jump.py`, which also runs
    the desktop checks below): 418–427 px, the drag's own, against 1565–3750 before, with
    `pulled` 35 ms after the program centred the cursor. On the desktop,
    tablet motion sets nothing, at an even pace or in fast strokes (a
    report a millisecond, with stops): a cursor on any tablet report of
    the last 150 ms counts as the user's, as Windows moves it after the
    report's raw input arrives, and a cursor only off the reports needs a
    second pull to the same point. A program's one-off `SetCursorPos` sets
    it until the mouse moves the cursor off that point, so the cursor
    follows relative steps for a moment and then the host's pointer again.
  - **A window of a program above the listener's level in front**:
    Windows then gives a background raw-input listener nothing at all, so
    every move and stop looks like a program moving the cursor. lyon-agent
    checks the window in front as it changes: a program whose token it
    can't read, or of a higher integrity level, and the detector says
    nothing until another window comes in front. `jump.py`'s detector runs
    unelevated, and an elevated window of its own gave it 38 false `pulled`
    in 10 s of tablet motion before this, none after. lyon-agent itself
    runs elevated (its logon task's highest run level), so an
    administrator's window doesn't blind it, and this was not what moved
    the cursor on the desktop above: that cause is still unknown.
  - **Polls**: every 8 ms, and every millisecond while a program holds the
    cursor (`pulled` or `recentre`). lyon-view's relative steps come once a
    frame, about every 8 ms too, and polls in step with them could keep
    finding the cursor off the point between a step and the game's next
    recentre: at 70 frames/s, `recentre` dropped for 120 ms in one run of
    two, and the game saw tablet positions again (5532 px).
  - **DirectInput games** (`tests/guest/dinput/lyon-dinputtest.c`,
    DirectInput 8's system mouse, `GetDeviceState`). In exclusive mode
    Windows hides the cursor itself while the game holds the mouse. A
    non-exclusive game that hides it (`ShowCursor`) looks the same to
    lyon-agent. Either way `hidden` locks the pointer before the first
    motion. Relative motion then arrives exactly (+200 and −200 sent, +200
    and −200 read: DirectInput reads raw motion, without Windows'
    acceleration). Tablet motion would be wrong: DirectInput reports it in
    the tablet's 0–65535 units (200 px back read −6830, 34× too fast), and
    it stops at the screen's edges. Not covered: a non-exclusive game that
    leaves the system cursor showing, since nothing tells lyon-agent who
    reads DirectInput. Such games usually hide it and draw their own.
  Measured: a stand-in for a game (`guest/pointer-test`: hidden, confined,
  raw input) gets the mouse's raw motion as soon as it hides the cursor and
  gives it back at its end. Windows hiding the cursor while one types (an
  option in its mouse settings) also locks the pointer, until the mouse
  moves: that shows the guest's cursor and ends it.
- **lyon-agent** (`guest/lyon-agent`) is lyon-view's helper in Windows:
  C# compiled in the guest by the .NET Framework's own `csc` (no Windows
  toolchain on the host, and nothing to sign: a user program, not a
  driver), installed by first logon or `lyon-ctl guest-tools`. A logon task
  runs it in each user's session, elevated, because virtio-serial ports open
  only for administrators and SYSTEM. It talks to lyon-view over the port
  `org.lyonvgpu.agent.0`, which QEMU hands lyon-view as a D-Bus chardev
  (`-chardev dbus,id=lyonagent`; lyon-view `Register`s a socket pair on
  `/org/qemu/Display1/Chardev_lyonagent`). One message per line, both ways,
  payloads in base64; the protocol is at the top of `lyon-agent.cs` and in
  `crates/lyon-view/src/agent.rs`. The port is opened once, for both
  directions, with overlapped I/O: on a synchronous handle a read waiting
  for the host would hold every write up.
- **The timer at 1 ms.** lyon-agent calls `timeBeginPeriod(1)` and holds
  it while it runs, for Vulkan apps that don't ask for 1 ms themselves (see
  Vulkan above). Two settings make it count for the whole guest:
  - Since Windows 10 2004, a request counts only for the process making it.
    `install.ps1` sets `GlobalTimerResolutionRequests` = 1 under
    `HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\kernel` to
    restore the old behaviour; Windows reads it at boot. If it is already
    set, to 0 or 1, `install.ps1` leaves it as it is.
  - Windows 11 ignores requests from a process with no visible window, which
    is lyon-agent. The agent opts out with
    `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION`.

  The idle cost was too small to measure: QEMU used about 9% of a core at
  either 15.6 ms or 1 ms. `guest/timer-check/timer-check.ps1` reports the
  guest's timer and how long `Sleep(1)` lasts in a process that asks for
  nothing.
- **The clipboard** is shared both ways, as UTF-8 text (LF line ends on the
  wire, CRLF in Windows) and PNG images, up to 32 MiB each; whole contents
  are sent at each copy, except a host image, sent only when a Windows app
  pastes it (below). Windows → host:
  lyon-agent listens with `AddClipboardFormatListener`, waits 150 ms for the
  app to finish writing, and sends text and `PNG` (or a `Bitmap` made into
  one); lyon-view offers it with `SDL_SetClipboardData` as text's usual MIME
  types and `image/png`. Host → Windows: SDL's clipboard event (Wayland
  sends the selection when the window gains the keyboard, and at each
  change while it has it) makes lyon-view read text and send it, and say
  `img=<id>` when the clipboard has `image/png`; lyon-agent puts the text on
  the clipboard, and `PNG` and `Bitmap` with delayed rendering (`LazyImage`,
  set without OLE's copy, so Windows calls back into it on the agent's UI
  thread). When an app pastes, the agent sends `getimg id=<id>` and waits
  (up to 10 s) for `img id=<id> png=…`, which lyon-view answers by reading
  `image/png` then (SDL wants its own thread for that) and encoding it on
  another. Before, it read and encoded the image on its main thread each
  time the window gained the keyboard, and the agent decoded it into a
  bitmap at once (113 ms for a 4K photo). A new id at each look renews the
  guest's offer, and the id only picks out the request: the image sent is
  the clipboard's current one. Windows → host stays eager: Plasma's
  clipboard manager (Klipper, keeping images by default) reads each new
  selection's image at once, and SDL hands data over in a callback on the
  main thread, so fetching on request would stall the display for the
  transfer. Windows' clipboard history, which would also read at once, is
  off in the guest. Neither side passes back what it just received (Windows'
  clipboard sequence number, a fingerprint of the last contents passed in
  lyon-view). Wayland takes a selection only from the focused window, so a
  copy in Windows while the window lacks the keyboard waits for it to gain
  it. `lyon-ctl set NAME --clipboard false` turns it off (lyon-view
  `--no-clipboard`). Measured: a 3840×2160 screenshot (5.9 MB PNG) from the
  host arrives intact in Windows as PNG and bitmap.
- **Formatted copies** go along as HTML and RTF (`html=`, `rtf=` in the
  `clip` message). Windows' "HTML Format" is UTF-8 after a header of byte
  offsets, the copied part between `<!--StartFragment-->` and
  `<!--EndFragment-->`. lyon-agent reads it and RTF as the app's bytes
  through the clipboard's COM `IDataObject` (.NET Framework's own reading
  decodes HTML Format as ANSI: `ü` comes out `Ã¼`). Windows → host: the
  whole document (its head has the styles Office's copies use; the
  fragment when an app gives no document), with a UTF-8 charset `<meta>` in
  front as Chromium writes on Linux, offered as `text/html`. Host →
  Windows: `text/html` (UTF-8, or UTF-16 with a byte-order mark) becomes
  HTML Format, the copied part being what markers say, else the body, else
  all of it. RTF passes as bytes, offered as `text/rtf`,
  `application/rtf` and `text/richtext` and read from the first of them
  present. `tests/guest/cliptest` checks the agent's conversion and a round
  trip through Windows' clipboard (`cftest.cs`), and an image on request
  (`lazytest.cs`: nothing asks for it until another process pastes, then
  PNG, CF_DIB and .NET's `GetImage` all give it).
- **Copied files** (Explorer's copy, a file manager's) are sent whole when
  copied, not pulled when pasted: pulling would need a FUSE file system on
  the host and COM virtual-file streams in Windows. `clip … files=` names
  the set (id, total bytes, the copied items' names), then `fdir`, `fput`
  and `fdata` lines (256 KiB of base64 each) carry it and `fend` closes it
  (`crates/lyon-view/src/files.rs` and the agent's `Files`). The receiver
  writes `<id>.part` in its staging folder and renames it to `<id>` when
  complete, so a paste that comes too early finds no file rather than half
  of one; only the latest set is kept (host:
  `~/.cache/lyon-ctl/clipboard/<vm>`, emptied when lyon-view starts;
  Windows: `%TEMP%\lyon-clipboard`, emptied when lyon-agent starts). Windows
  → host: lyon-view offers the set at once as `text/uri-list` and
  `x-special/gnome-copied-files` (Wayland takes a selection only from the
  focused window), never waiting for it in SDL's callback (Klipper reads
  each new selection at once, and a wait there would stall the display).
  Host → Windows: lyon-agent puts `CF_HDROP` (and Preferred DropEffect
  copy) on the clipboard once the set has arrived. Received paths must be
  plain names below the set (no root, `..` or empty parts; on Windows,
  characters it refuses become `_`, trailing dots and spaces go, device
  names such as `CON` get a `_`). Folders are sent whole; links to folders
  inside them are skipped (they could loop). A new copy stops a set still
  being sent; a sender waits while more than 8 MiB is queued for the
  channel, and lyon-agent sends in batches so the pointer's state goes on
  between them. Sets over 4 GiB are not sent. Measured: 200 MB from
  Windows in 0.41 s (about 500 MB/s), byte for byte.
  `tests/guest/cliptest/filestest.cs` checks the agent's receiver against
  lyon-view's sender (`LYON_FILES_EXPORT=DIR cargo test export_lines --
  --ignored`) and its own round trip.
- **Closing the window** leaves the VM running (`lyon-ctl view` opens it
  again); the VM's end closes the window. One window per VM: lyon-view holds
  `viewer.lock` in the VM's runtime folder.
- Debugging: `LYON_VIEW_TRACE=1` logs every listener call and per-5 s frame
  rate, draw time (split into swapchain acquire, waits for a blit, and how
  often the guest's buffer had a GPU job in flight on it) and frame gaps.
  It also logs each gap over 1.5 refresh periods with the host's clock and
  the main loop's lag, to lay against `tests/guest/frametest`'s log of
  DWM's composes in the guest (whose clock `guest-get-time` relates); `LYON_VIEW_DUMP_DIR=DIR` writes the frame
  as a PPM at each scanout change and whenever `DIR/request` exists (each
  takes about 0.5 s at 1920×1080 and holds the window and the guest's next
  frame meanwhile). Both are
  read from `lyon-ctl start`'s or `view`'s environment. The viewer's log is
  `logs/viewer.log` in the VM's folder. QMP `screendump` cannot see blob
  scanouts.

## Not clashing with reims-vgpu

| | reims-vgpu | lyon-vgpu |
|---|---|---|
| CLI | `~/.cargo/bin/reims-ctl` | `~/.cargo/bin/lyon-ctl` |
| data | `~/.local/share/reims-ctl` | `~/.local/share/lyon-ctl` |
| QEMU | `~/.local/share/reims-ctl/qemu` | `~/.local/share/lyon-ctl/qemu` |
| host libs | linked into its QEMU | `~/.local/share/lyon-ctl/lib` (rpath, never system-wide) |
| runtime | `$XDG_RUNTIME_DIR/reims-ctl` | `$XDG_RUNTIME_DIR/lyon-ctl` |
| udev | `70-reims-ctl-usb.rules` | none |
| shared folders | none | the system's `/usr/lib/virtiofsd`, one per VM with a share, its socket under the runtime folder |

Both can run at the same time; they share only the GPU, through Vulkan.

## Data safety

- Disks are qcow2 files in the VM's folder; nothing writes a block device.
- Stop is ACPI power-down through QMP, waiting for the guest, with power-off
  only after a timeout or when asked.
- One QEMU per VM, enforced by a lock file on the disk's folder and QEMU's
  own image locking.
- A shared folder (`set --share`) is served by virtiofsd as the user, in a
  user namespace of its own, and lyon-ctl refuses one that holds or lies
  inside lyon's or reims-vgpu's data: Windows never reaches a disk image.
  Its device is added last and only with a share, so no other device's PCI
  slot moves (Windows would take a moved device as new hardware).
