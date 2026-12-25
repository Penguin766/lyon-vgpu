# Roadmap

## Done

- [x] Architecture chosen and verified: UTM's `viogpu3d` v0.6 is
      attestation-signed (catalog signer: Microsoft Windows Hardware
      Compatibility Publisher), binds `PCI\VEN_1AF4&DEV_1050`.
- [x] Host stack builds reproducibly (`scripts/install-host.sh`): DXVK-native,
      vkd3d-proton, virglrenderer with Neptune + Venus, QEMU (10.0.12-utm
      then; 11.2.0 since 2026-12-21).
- [x] QEMU realises `virtio-vga-gl,neptune=on,venus=on,blob=on,hostmem=4G,
      refresh_rate=120000` under KVM.

- [x] **lyon-ctl** (`crates/lyon-ctl`, [docs/lyon-ctl.md](lyon-ctl.md)):
      `create`, `start`, `stop`, `list`, `status`, `set`, `eject`, `command`,
      `doctor`.
- [x] **Unattended Windows 11 LTSC install** from the user's ISO, with
      Microsoft-signed virtio-win drivers and viogpu3d.
- [x] **Windows 11 Pro** (`create --edition pro`, from Microsoft's Windows
      11 ISO; the image by name, the generic Pro key, unactivated until the
      user's own key): installed and checked by hand (2026-12-23). New
      VMs of every edition also get no BitLocker device encryption.
- [x] Fixed a QEMU bug that hid the TPM from x86 guests (a lyon patch on
      UTM's QEMU 10; QEMU 11 doesn't have the bug): the CRB device was appended to an ACPI scope
      already emitted, so Windows Setup blocked on "TPMVersion 0".

- [x] **First accelerated boot** (2026-12-20): viogpu3d loads on retail
      Windows 11 IoT Enterprise LTSC (no test signing); DWM and apps create
      D3D11 devices through Neptune on DXVK on the RX 6600 and present through
      dmabuf-shared surfaces; the display runs at 120 Hz from the EDID.
- [x] **Viewer** (2026-12-21, `crates/lyon-view`): QEMU's D-Bus display in
      an SDL3 window drawn with Vulkan, the guest's dmabuf scanouts imported
      and blitted into a MAILBOX swapchain with no CPU copy; 120.0 frames/s
      measured with frame gaps of 8.33 ± 0.24 ms; the guest takes the
      window's size; keyboard grab and release chord; absolute pointer;
      borderless toggle. Two QEMU fixes for D-Bus clients (the flip fix,
      upstream since QEMU 11; memory surfaces, now `patches/qemu/0016`).
- [x] **The whole boot drawn** (2026-12-21, `patches/qemu/0018`): Windows'
      boot spinner (about a second, virglrenderer's GL scanouts, which
      export without a modifier) now shows. QEMU copies such a scanout into a
      linear buffer at each update; before, lyon-view kept the firmware's
      last frame. Checked with a boot: 16 copies at 1024×768 and 2 at
      1920×1080, the spinner where Windows draws it, then Windows' own
      frames as before.
- [x] **Frame gaps around animations told apart** (2026-12-21,
      `tests/guest/frametest`): the longer gaps (up to 42 ms, seen as an
      animation started and ended) are Windows' own. DWM composes only when
      something changes, and as a program starts or exits or a window
      opens it pauses for 50–90 ms. `lyon-frametest` logs every DWM
      compose (its `qpcCompose`, polled each millisecond) and its own
      presents. `LYON_VIEW_TRACE=1` logs each viewer gap over 1.5 refresh
      periods with the host's clock. Laid side by side, each long viewer
      gap matches a DWM pause (DWM 58.3 ms, viewer 57.4 ms; DWM 91 ms,
      viewer 91.4 ms). Over 24 window open, animate and close cycles,
      frames ran 8.33 ms ± 0.41 with none over 11.3 ms while animating.
      What the display path adds: about one frame in ten seconds arrives
      4–6 ms late (a 12.8–14.4 ms gap, then a short one), mostly the
      first frame after an idle desktop. It arrives late in the viewer's
      D-Bus thread, before its main loop (which lags 0.04–0.10 ms). Neither
      QEMU nor the host GPU holds it; Windows submits the frame late:
      - QEMU passes each flush on at once: in three traced runs (about
        11,000 frames), every viewer gap matched the interval between the
        guest's resource flushes to within 0.1 ms. The trace came from
        QEMU's own events (flushes, fences, D-Bus updates; `log
        trace:EVENT` through the monitor), each line timestamped as it
        reached the VM's log.
      - The host GPU finishes fast: submit to fence 0.01 ms median, 1.5 ms
        at the 99th percentile, at most 2.6 ms inside a long gap. A host
        test of a 1920×1080 clear and copy after up to 1 s idle took
        0.29 ms median and under 1 ms at most, so the RX 6600 doesn't
        wake slowly.
      - In each long gap the guest submitted the frame's last GPU work
        near the gap's end, and flipped 0.16 ms after its fence. The time
        goes between DWM starting a compose and Windows' driver submitting
        it, inside the guest, where only the UMD (UTM's binary) could tell
        more.
- [x] **Mouse for games** (2026-12-21): lyon-agent in the guest reports
      the cursor hiding over a virtio-serial port; lyon-view then locks the
      pointer and sends relative motion to a `usb-mouse`
      (`patches/qemu/0017`); `lyon-ctl guest-tools`. 2026-12-22, checked
      by hand: vkQuake 1.38; games that recentre a visible (or blank)
      cursor, detected by lyon-agent's `recentre`
      (`tests/guest/pointer/recentre.cs`); DirectInput 8 in exclusive mode,
      whose cursor Windows hides, with relative motion arriving exactly
      (`tests/guest/dinput`). No camera jump as a recentring game takes the mouse
      (lyon-agent's `pulled`, relative steps before the lock): measured
      on QMP, then checked by hand with `recentre.exe` (2026-12-22).
- [x] **Clipboard** (2026-12-21): text and PNG both ways through
      lyon-agent; `lyon-ctl set --clipboard`. 2026-12-22: HTML and RTF
      both ways; copied files both ways (sent when copied, staged, 200 MB
      from Windows in 0.41 s); a host image sent only when a Windows app
      pastes it (Windows' images stay eager, as Klipper reads them at once).
      All checked by hand both ways, and by `tests/guest/cliptest`.
- [x] **The guest clock at 08:39** (looked into 2026-12-22): not a fault.
      The event stamped 08:39 was the installed Windows' first boot, during
      Setup (System log record 1: started at 07:39:15Z). Setup's default
      time zone is Pacific (UTC−8), so it read QEMU's clock (local time,
      `-rtc base=localtime`) 9 hours ahead; a minute later the unattended
      install's time zone (W. Europe, UTC+1) set it back by exactly that
      (record 142: "Time Delta: -32400002 ms"). It looked like a later boot
      only because a listing sorted by time showed no dates. Every boot
      since starts at the right time. Harmless: only what Setup wrote in
      that minute carries a time 9 hours ahead.
- [x] **Refresh rate from the host screen** (2026-12-21): `--refresh auto`
      (default) takes the screen's current mode at each start
      (`lyon-view --probe`); the viewer flags a screen of another rate.
      2026-12-22: the viewer offers a new screen rate to QEMU at once
      (`UIInfo.Apply`), and Windows takes it at its next restart, without a
      VM restart. Restarting only Windows' display device takes it too (tried
      120 → 60 → 120 Hz), but crashes Explorer and DWM in UTM's
      `neptune_umd.dll`, so lyon doesn't do it.
- [x] **Caps/Num Lock** (2026-12-21): the guest's follow the host keyboard's
      (QEMU's `Keyboard.Modifiers` against SDL's modifier state).
- [x] **Held keys repeat** (2026-12-23), at the host's rate: the host's
      repeats go on to QEMU's PS/2 keyboard, which doesn't repeat by
      itself. Checked by hand.

- [x] **D3D11 and D3D12** (2026-12-21): `lyon-d3dtest` passes on both
      (drawing, instancing, compute and readback; 120.9 frames/s at vsync with
      no late frames). Shader model 6 is withheld by the host capset; see
      architecture.md. A QEMU listener leak (a lyon patch, upstream since QEMU 11) and DXVK's
      relocation log noise (`patches/dxvk/0001`) are fixed.
- [x] **Vulkan on Venus** (2026-12-21): `lyon-vktest` passes (fences,
      memory coherency, drawing, compute, a swapchain). Write-combined system
      memory wasn't coherent in the guest, so fences never signalled; fixed
      on the host (`patches/virglrenderer/0001`, `VKR_DEBUG=cached_maps`).
      Waits still sleep a Windows timer tick (16 ms by default, about 1 ms
      with `timeBeginPeriod(1)`), and FIFO doesn't pace to vblank; see
      architecture.md.
- [x] **A 1 ms timer for the whole guest** (2026-12-21): lyon-agent holds
      `timeBeginPeriod(1)`, and `install.ps1` sets
      `GlobalTimerResolutionRequests`, which Windows reads at boot. After the
      restart, `Sleep(1)` in a program that asks for nothing took 2.2 ms
      instead of 15.8, and `lyon-vktest` without its own request ran at full
      speed (a fence in 1.5-2 ms, 1003 frames/s offscreen). No idle cost
      measurable.

- [x] **Interactive interface** (2026-12-21): `lyon-ctl` without a command,
      after reims-ctl's (ratatui): the VMs and their details, a menu per VM,
      forms to create a VM and edit its settings, logs, the start script,
      doctor; work on threads reporting its steps; the wait for Setup.
      Tested by rendering into ratatui's test backend, and run against the
      live VM in tmux.

## Next

1. **Viewer, still to check or do**:
   - games' mouse: a game reading non-exclusive DirectInput with the
     system cursor showing isn't detected (nothing tells lyon-agent who
     reads DirectInput);
   - the camera jump as a recentring game takes the mouse is back (lyon-view
     ignores `pulled`): with it on, the cursor ran ahead and snapped back
     now and then on the desktop with a real mouse, not reproduced over
     QMP (whose test detector runs unelevated, unlike lyon-agent); with it
     off the desktop is right again (checked by hand, 2026-12-23). Back on only
     after finding, with real-mouse logs, what sets `pulled` there;
   - OpenGL: Windows installs Microsoft's Compatibility Pack by itself
     (OpenGL 4.2 on D3D12, fast), and with it Dozen, which takes Vulkan's
     first GPU from Venus. guest-tools should set
     `VK_LOADER_DRIVERS_DISABLE=*dzn*` machine-wide (and new VMs from the
     start); see architecture.md, OpenGL. Zink (OpenGL 4.6) waits in 16 ms
     steps
   - hardware video decoding (H.264, H.265, VP9, AV1): none, checked
     2026-12-25. Neptune creates D3D11 and D3D12 devices without
     `ID3D11VideoDevice` or `ID3D12VideoDevice`, and Venus offers no
     `VK_KHR_video_decode_queue` (RADV has H.265 decode on the host). Video
     decodes on the guest's CPU in players with their own decoders (VLC,
     mpv). The signed guest driver cannot be made to decode (tested
     2026-12-25): apps get Microsoft's d3d11.dll and d3d12.dll, which ask
     the driver's video DDI, and Neptune's DDI layer (Triton, in
     utmapp/mesa) has none, so the request never reaches the host, where
     the protocol and DXVK's video device (decoders stubbed) would carry
     it. The installed neptune_umd.dll has no D3D11CreateDevice export to
     go around the runtime, and Venus has no Vulkan Video in its protocol.
     Hardware decoding needs a new driver build: a video DDI in Triton
     (upstream, signed by UTM), host decoders in DXVK on Vulkan Video, or
     Vulkan Video in Venus. Without a driver change, only a Media
     Foundation decoder that decodes on the host, for Media Foundation
     apps;
   - follow a refresh change at once, not at Windows' next restart: needs
     viogpu3d to re-read the EDID on a display event (an unsigned driver),
     or a `neptune_umd.dll` that survives a display-device restart.
2. **Games** (checked 2026-12-21 with Unigine Superposition 1.1, Godot 4.8
   and vkQuake 1.38; VC++ 2015–2022 redistributable installed in the guest):
   - D3D11 windowed is right and even (Superposition 1080p High: 48.7 fps
     average, frame gaps 20 ms ± 1).
   - D3D11 exclusive fullscreen with the host GPU as the limit: was 3
     frames/s in bursts (the game ran 1.3 s ahead of the GPU); a frame-latency
     limit in Neptune (virglrenderer patch 0002) and lyon-view answering QEMU
     at submission (no longer after its blit) bring it to an even 33
     frames/s, and DXVK firing fence events in value order (DXVK patch
     0002) to 92–107 frames/s, 10 ms apart. A Neptune limit of 2 changed
     neither frames/s nor the 25 ms latency (the guest's DXGI limit of 3
     sets it), so the default stays 3.
   - D3D12 shader model 6 (tried 2026-12-21): with the DXIL capability bit
     (then `NPT_CAPSET_CAPS=193`, off by default) the UMD reports SM 6.6 and
     `lyon-d3dtest` still passes, but Godot's D3D12 renderer crashed the
     host render server. Two of Godot's 177 shaders (both variants of
     `SdfgiDirectLightShaderRD`) come out of vkd3d-proton's dxil-spirv
     (pinned at 7ecda135, 2026-06-29) as invalid SPIR-V: a block leaves a
     selection construct without a structured exit (`spirv-val`). RADV
     doesn't check its compile result for such input and crashes. Upstream
     dxil-spirv (5544e408) fixes it: all 177 shaders valid, all 111 compute
     pipelines built on RADV, and vkd3d-proton builds against it unchanged.
     It is now pinned in `install-host.sh`. With the bit, Godot's D3D12
     renderer runs at 120 fps in all four GI modes (SDFGI included),
     frames matching Vulkan's. After more D3D12 programs (below), lyon-ctl
     sets the bit for new VMs: `gpu.dxil`, `set --dxil`, passed as
     `NPT_CAPSET_DXIL` (virglrenderer patch 0003, which sets or clears the
     bit alone instead of replacing the whole word). `tests/host/d3d12-pso` tests
     shaders on the host without the VM, from a copy of Godot's shader
     cache.
   - D3D12 programs with the DXIL bit (2026-12-21):
     - Godot 4.8 demos: truck_town 120 fps; graphics_settings 345–387 fps
       (it turns vsync off, which D3D12 allows; Venus has no unsynced mode,
       so on Vulkan it falls back to vsync at 120). Frames match Vulkan's.
     - Eleven more Godot 4.8 3D demos (antialiasing, decals,
       material_testers, occlusion_culling_mesh_lod, particles,
       sky_shaders, volumetric_fog, variable_rate_shading,
       lights_and_shadows, platformer, voxel), each on D3D12 and on Vulkan
       at 1920x1000, capped at 120 fps: all run at 120 fps (median) on
       both, with no errors in Godot's output and none on the host. Frames
       match (mean difference 0.06–0.24) except where the demo animates
       (moving lights, fog volumes, particles, clouds; checked by eye).
       variable_rate_shading falls back cleanly where the UMD reports no
       VRS.
     - Not a bug: the particles demo's CPU explosion seemed to vanish in
       some runs, first on Vulkan only, then on either API. A probe
       autoload (on a copy of the demo) showed Godot holding all 400
       particles active and in view in every run, on both APIs, and 24
       probed runs all showed the explosion. Each burst ends in faint dark
       smoke and a gap that look empty in a frame. The capture times line
       up the same way with the bursts within a run, so a run's few frames
       could all land there. The dark patch under it is the tester's
       scorch decals, not a shadow. Kept from the dig: a `lyon-vktest`
       check of a BC3 texture's whole mip chain on Venus (uploaded per
       level, read back and sampled; all 10 levels right).
     - Wicked Engine 0.72.156 (DXC-compiled DXIL, D3D12 by default): fixed
       by vkd3d-proton patch 0001. With it the editor runs on D3D12 with no
       errors in its log, and the Sponza sample scene looks the same as on
       Vulkan: the aligned viewports differ by a mean of 2.56 out of 255,
       about what Wicked's temporal effects change between frames.
       Before the patch, two
       `Close()` calls failed with E_FAIL in its first frame and the device was
       removed (DXGI_ERROR_INVALID_CALL); it ran on Vulkan. The cause,
       from the D3D12 debug layer (Windows' Graphics Tools, now installed
       in win11): its MSAA render passes resolve with a source rectangle,
       which Microsoft's runtime allows only at programmable sample
       positions tier 1 or above. vkd3d-proton reports tier 0 (its
       `SetSamplePositions` is a stub), the UMD passes that on, and the
       runtime rejects the pass. Under Proton there is no Microsoft runtime
       in front, so it never shows there. vkd3d-proton patch 0001 reports
       tier 1 (its `ResolveSubresourceRegion` handles rectangles).
       `lyon-d3dtest` checks it ("render pass resolving 4x MSAA with a
       source rectangle"; it failed before the patch and passes with it,
       45 of 45 checks).
     - The debug layer also flags an `OMSetRenderTargets` with a 6-layer
       render target and a 1-layer depth buffer (Wicked's environment
       probe). That needs `OPTIONS19.MismatchingOutputDimensionsSupported`,
       which the UMD can't report at its DDI revision (0082). It is only a
       debug-layer check: Wicked runs without errors after the fix.
     - Ruled out on the way, as `lyon-d3dtest` checks that pass: BC6H blocks
       copied from R32G32B32A32_UINT, compute and copy queues with a
       cross-queue fence, `CreateCommandList1` lists over several frames,
       lists recorded on worker threads and closed on the main thread, a
       render pass draw. `tests/guest/odscap` catches the UMD's
       `OutputDebugString` diagnostics ("Triton: ...") to a file.
   - WebGPU in Edge 159 (2026-12-21, `tests/guest/webgpu`): off by default
     here. Chromium offers WebGPU on Windows only for the vendor IDs of
     NVIDIA, AMD, Intel, Microsoft and Qualcomm, and the guest GPU is Red
     Hat's 0x1af4. The rule is "crbug.com/446254136: Limited support /
     testing currently available on Windows", read from Edge's own
     `msedge.dll`. `--disable-dawn-features=adapter_blocklist` skips only
     this check.
     - Dawn on D3D12 (SM6 via DXC; shader-f16, subgroups 32–64): compute
       and a 4x MSAA draw are right, but presenting to a canvas loses the
       device. Chromium opens its D3D11 compositor's textures in D3D12,
       and UTM's UMD logs `12.OpenHeapAndResource -- NOTIMPL` (the
       runtime then removes the device). Needs the UMD; any D3D12 program
       opening a texture shared by D3D11 hits the same.
     - Dawn on D3D11 (`--use-webgpu-adapter=d3d11`): all checks pass and
       the canvas animates at 120 fps, frame gaps 8.33 ms ± 0.24. No
       subgroups (SM5).
     - So WebGPU works in Edge with both switches. `guest-tools` and first
       logon add "Microsoft Edge (WebGPU)" to the Start menu with them, in
       a profile of its own (`guest/edge-webgpu`).
   - Two UMD warnings in D3D12 programs, both harmless (looked into
     2026-12-21, from the UMD's own strings and code):
     - "host refuses a ROW_MAJOR texture on a CPU-visible heap
       (0x80070057)": the UMD's own test at device creation of whether
       textures can have a CPU address. vkd3d-proton turns it down (a
       ROW_MAJOR texture needs `ALLOW_CROSS_ADAPTER`), and the UMD then
       reports `MEMORY_ARCHITECTURE.UMA` 0. That is right for a discrete
       GPU and what Proton reports. Passing the test would claim UMA.
     - "shared texture: unmapped DXGI format 39/60, assuming BGRA8"
       (R32_TYPELESS, R8_TYPELESS): the UMD labels a shared texture's
       guest allocation with a virtio-gpu format from a table of the
       formats that can be shown on screen (BGRA8, BGRX8, RGBA8, RGB10A2),
       after a fuller table that it uses only in some cases. The label
       matters only for showing the texture. The size comes from the host
       (width × height × 4 only if the host gave none), and the host's
       descriptor keeps the real DXGI format.
   - Vulkan (Venus) runs Godot and vkQuake. FIFO is paced to vertical blank
     by a layer in the guest (`guest/vk-pacing`, 2026-12-21): Godot 120 fps
     (was 211–229 unpaced), frame gaps 8.33 ms ± 0.55–0.92 (was ± 1.47);
     vkQuake ± 0.26–0.58 ms (was ± 1.2–2.7, with hitches up to 98 ms). A
     game slower than the refresh rate isn't held (Godot `--max-fps 90` and
     `100`: 90 and 100 fps, where double-buffered vsync would give 60).
   - Mouse capture works in vkQuake (by hand, 2026-12-22).
   - D3D12 programs that need shader model 6 (2026-12-22): AMD's FidelityFX
     SDK 2.3 samples (prebuilt, with their own Agility SDK and runtime DXC
     compiles).
     - FSR (3.1.5 upscaler, 3.1.6 frame generation, Sponza): frames
       right; 1200-frame benchmark at 1920x1000 (render 1280x666) 36.7
       frames/s, 79 shown with frame generation. The CPU side limits it
       (29 ms a frame, 22.7 of them in the render modules' recording);
       the GPU's own share is about 12 ms (shadows 7.8, G-buffer 1.5,
       FSR upscaler 0.9, from its timestamps after the fix below).
     - Radiance cache (NRC): path-traced scene right, 57–64 fps, on its
       reference backend: the ML one needs WMMA, which vkd3d-proton
       refuses on RDNA2 ("Missing sufficient features to expose WMMA"),
       as Windows would on this card.
     - Denoiser: stops at "Building acceleration structure requires RT
       1.0". The host offers DXR 1.1, but UTM's UMD reports no ray
       tracing ("state objects, acceleration structures and DispatchRays
       DDI not implemented", its own string), though Neptune's protocol
       carries the calls. Needs the UMD.
     - Found on the way: every D3D12 GPU timing was 10x too long (the FSR
       overlay showed "GPU time 109 ms" at 39 fps). The guest's D3D12
       runtime takes the timestamp frequency and clock calibration from
       viogpu3d, which reports Windows' performance counter (10 MHz),
       while the values come from the host GPU (100 MHz on RDNA). D3D11 is
       right: DXVK reports its own frequency. Games that size their
       resolution by GPU time would drop to their lowest. vkd3d-proton
       patch 0002 converts timestamps to `VKD3D_TIMESTAMP_FREQUENCY`,
       which lyon-ctl sets to 10 MHz; `lyon-d3dtest` and vkd3d-proton's
       new `test_query_timestamp_frequency` check it. In the guest after
       a restart: 400 dispatches 8.17 ms by timestamps in 8.98 ms of wall
       time (was 83 ms in 9.3), and FSR's pass timings a tenth of before
       at the same frame rate.
     - The CPU side of FSR (2026-12-22): its render thread spent 87% of
       its time blocked in the UMD, in `CreateCommandList`, which Cauldron
       calls for every render module every frame. Recording itself is
       cheap (`lyon-d3d12cost`: about 20 ns a recorded call, a 6,000-call
       frame in 0.14 ms), but a direct list's creation waited 1.5 ms for
       34 us of host work. The UMD waits for a reply with 256
       `SwitchToThread` calls (about 45 us), then sleeps 1 ms at a time;
       the host's ring thread, sliding into longer relax sleeps (and the
       default 50 us timer slack) after each reply, answered too late, and
       the guest, having overslept its 1 ms idle timeout, rang a doorbell
       through virtio as well. virglrenderer patch 0004 keeps the ring
       thread polling closely for 2 ms after its last command
       (`NPT_RING_HOT_US`). FSR: 36.5 -> 47.0 frames/s, render modules
       23.1 -> 16.8 ms a frame; default buffer creation 389 -> 16 us, an
       empty submit-and-wait 394 -> 120 us. The ring thread's CPU went
       from 14% to 39% while FSR runs.
     - The host profile (`NPT_DEBUG=profile`, 2026-12-22; it costs FSR a
       quarter of its frame rate while on): the host replays a whole FSR
       frame, some 30,000 commands, in about 4 ms, 0.03-0.15 us a call.
       The exception was `CreateCommandList`, 143 us on the host, longer
       than the guest's spin, so each of the 16 a frame cost a millisecond.
       A sampler on the ring thread (`tests/host/thread-sample`:
       `perf_event_open`, user time and the code addresses on the stack)
       put that in RADV allocating a command
       buffer and its GPU memory, and a vkd3d build tracing allocators
       showed why: the guest's runtime creates lists closed, so its UMD
       creates each host list on one private allocator, Closes it at once
       and Resets it onto the application's. That allocator is never
       Reset, so every list left it an empty command buffer for good:
       11,716 in a 13-second run, and FSR's render server grew by 3 GB of
       VRAM in 40 seconds (2.7 to 5.7 GB) and 25 MB/s of resident memory.
       Every D3D12 program that creates lists as it runs leaked so.
       virglrenderer patch 0005 creates the list closed and defers the
       Reset to the list's first use, which never comes when the next
       call is that Close. After it: VRAM flat at 1.8 GB and 126 MB
       resident through the run; FSR 49.1 -> 54.1 frames/s, render modules
       15.6 -> 5.3 ms of CPU a frame; `lyon-d3d12cost`'s direct
       CreateCommandList + Close + Release 1,281 -> 88 us; lyon-d3dtest's
       D3D12 offscreen 26,800 -> 29,900 frames/s. vkd3d-proton's
       `recycle_command_pools`, tried first on the theory that FSR churns
       allocators, did nothing for it and was left out.
     - Still left: a direct list's creation also sends a `COM_RELEASE`
       through the kernel driver (`D3DKMTSubmitCommand`, most of the
       remaining 88 us), in the UMD's and Windows' hands.
     - What holds FSR at 54-68 frames/s (2026-12-22): not the GPU, which
       ran 65-70% busy and so clocked down (700-2,265 MHz of 2,900), and
       not Neptune's frame-latency limit (`NPT_MAX_FRAME_LATENCY=0` gave
       the same 61-65 frames/s). With the sample's FPS limiter and vsync
       off it renders 68 frames/s; fullscreen changes nothing. The guest
       main thread (stack sample, d3d12core.pdb publics) spends about 45%
       of a frame in frame generation's Present polling a fence, and about
       22% in `CGraphicsCommandList::ResetState`: the UMD makes every list
       Reset a round trip and waits until the ring head passes it (256
       SwitchToThread, then high-resolution timer sleeps of at least
       1 ms). The ring thread dispatches a frame in about 3.2 ms to the
       guest's 2.2 ms of recording, so Resets late in a burst miss the
       45 us spin and pay a whole millisecond. Frame generation's pacing
       then stretches the frame by about twice what recording costs. A
       fifth of the ring thread's samples sit on the load of each command
       header (`npt_context_dispatch_one_command`), from the ring copy it
       decodes. Not a cold copy: a prefetch 512 bytes ahead left that share
       and FSR unchanged (52-54 frames/s default, 59 without vsync), and a
       host test showed no cost loading just-copied ring bytes; the thread
       takes no page faults. The guest reads the ring head as "done" (reply waits), and
       so do other ring threads (`npt_ring_wait_peer_seqno`), so answering
       a Reset before the commands ahead of it would need a separate
       executed head. The UMD's disassembly rules that out without deep
       copies: it also reuses its side buffer, pooled shmem blocks and
       per-slot memory once the head passes them (architecture.md, "What
       the ring head means to the guest"). Copying side-buffer chunks
       before decoding them changed nothing either: FSR's commands come on
       the ring itself. Sampling on CPU cycles instead of the task clock
       put 21% of the ring thread's user cycles on the header load and 17%
       on the full fence after each head publish to the shared ring
       control memory. virglrenderer patch 0006 publishes the head only
       when something waits on it, after a command that wants a reply, at
       the end of each read and every 16 KiB (`NPT_RING_PUBLISH_BYTES`,
       0 = after every command). The dispatch hotspot fell from 27% to 10%
       of the ring thread's cycles; FSR's RM Executes 5.5-6.1 -> 3.5-4.1
       ms, 52.8-53.9 -> 58.1-59.2 frames/s as shipped and 59-65 -> 69.6-69.8
       without vsync and limiter. lyon-d3dtest 0 failed (vsync 120.78 and
       120.74 frames/s, no late frames); d3d12cost unchanged within noise.
     - Still left there: the Reset round trips themselves, and frame
       generation's pacing, which doubles whatever recording costs.
     - Per-command host cost after 0006 (cycle samples of FSR's ring
       thread): Neptune about 33% (decode and dispatch 19%, object lookups
       6%, the rest per-command bookkeeping), RADV 20%, vkd3d-proton 15%,
       libc 9%, polling while idle about 20%. Neptune's share is spread
       over the whole decode, COM-call, method-switch, lookup and
       vtable-call chain with no hot instruction; about one branch miss and
       a third of an iTLB miss per command. At ~1.8 million commands/s
       that is ~120 cycles of Neptune and ~170 of backend per command,
       ~1.9 ms of host work per frame against ~2.2 ms of guest recording.
       In the guest the Reset waits fell from 22% to ~10.5% of the main
       thread, and ~63% is now frame generation polling a fence for GPU
       progress (host fence feedback every 100 us while values are
       pending). The GPU stays ~67% busy and mostly between 1.5 and
       2.5 GHz, its memory at the 96 MHz idle level 16-19% of the time.
     - amdgpu's `3D_FULL_SCREEN` power profile (set by hand, root) changed
       nothing: 59.0/59.7 frames/s as shipped, 69.1 without vsync and
       limiter, memory still at 96 MHz part of the time. The clocks follow
       the load; they don't set it. Without vsync the frame is 14.5 ms:
       RM Executes 3.7 + EndFrame 10.0 on the CPU, while the GPU passes
       add up to 7.5 ms (plus frame generation's own interpolation). So
       recording and GPU work run one after the other, not overlapped:
       frame generation's Present waits on a fence for GPU progress before
       the next frame is recorded.
     - Which fence (frame generation 4.0.1; FidelityFX SDK v2.3.0
       `FrameInterpolationSwapchainDX12.cpp`, matched against the DLL's
       disassembly): the game thread's `Present` at `+0xc013` spins on
       `compositionFenceCPU` for the previous frame, which the presenter
       thread signals once it has composited that frame's real image.
       Before that the presenter spins on `compositionFenceGPU` for the
       interpolated image's composition (57% of its samples, `+0xd378`;
       the pacing wait at `+0xd395` is 25%). The composition runs on frame
       generation's own HIGH-priority DIRECT queue, but RADV exposes one
       graphics queue (`queueCount = 1`, hardcoded in
       `radv_physical_device.c`), so vkd3d-proton puts it on the game's
       VkQueue, behind the next frame's rendering the game has already
       submitted. Traced with `LYON_VK_TRACE_DIR` (vsync off, 13–16 ms
       cycles): the game submits frame N (7.7–9.5 ms of GPU); the
       interpolated composition of N−1 follows 0.6–3 ms later, because the
       presenter starts it only after presenting N−2's real frame half a
       frame after its interpolated one; it then waits 6–7 ms behind frame N
       (47% of frame generation's submissions had game work ahead of them,
       median 6.3 ms to complete against 0.19 ms without). The real
       composition comes about 1.4 ms after that, which releases the game
       thread, and the GPU idles 4.5–5 ms while the game records frame N+1.
       A second Vulkan graphics queue wouldn't help: amdgpu exposes one
       graphics ring on the RX 6600 XT (`AMDGPU_INFO_HW_IP_INFO`
       `available_rings 0x1`; four compute rings, two DMA), it runs jobs in
       order, and the composition is a draw, so it can't move to a compute
       ring. With vsync on at 120 Hz, two presents per real frame cap the
       sample at 60 fps, and since 0006 it runs at 59–59.7. Without vsync,
       recording time comes off the frame 1:1, so that is the lever left.
     - Where recording time goes (vsync off, 69 frames/s): ~4 ms of the
       14.4 ms frame. 11% of the main thread is `CreateCommandList`
       waiting in `ResetState`, 9.8 of it asleep in the UMD's 1 ms timer.
       Not the ring thread waking late: `NPT_RING_HOT_US=20000`, polling
       through frame generation's wait, changed nothing (10.7%, 69.65
       frames/s). A temporary statistics build showed it: every guest
       oversleep (~125/s, 0.5-1.5 ms before its next command) follows a
       reply to `COM_QUERY_INTERFACE` (transport 0x00020001), which the UMD
       sends for each new list. Those replies are answered within 20 us of
       being read but sit 45-300 us behind the recording queued ahead of
       them, past the UMD's 45 us spin. The ring thread's CPU then: 33%
       recording (vkd3d-proton and Neptune's lookups), 22% the decode
       loop, 32% polling, `CreateCommandList` 1.5% (~14 us each), `Close`
       1%, `ExecuteCommandLists` 2.5%. The host takes about as long over a
       frame's commands as the guest takes to write them, so no
       per-command saving gets the backlog under 45 us. Next: a per-ring
       executor that runs list recording behind the ring thread, so that
       reply commands safe to run ahead (`CreateCommandList`,
       `QueryInterface`) are answered at once; ~1.4 ms a frame.
     - The ring executor (virglrenderer patch 0007, `NPT_RING_EXECUTOR=1`,
       off by default, 2026-12-22): each ring gets a second thread that
       replays the reply-less D3D12 commands and `COM_RELEASE`s, the head
       passing them as soon as they are copied, while the decode thread
       answers `QueryInterface` and `CreateCommandList` ahead of them when
       nothing queued can matter (see architecture.md). The first rule,
       no `QueryInterface` ahead while any release was queued, refused
       ~350 a second in FSR, each waiting ~400 us for the executor, and
       with the guest no longer held back the backlog grew: the render
       thread spent 49% of its time in that reply wait and the frame rate
       didn't move. `NPT_RING_EXEC_STATS=1` showed it; refusing only when
       an id of the source's COM identity has a release queued leaves
       none. Then: the render thread's recording ("RM Executes") 10.7 ->
       2.8 ms a frame, the executor 27% of a core and the ring thread 29%,
       but FSR at 67-69 frames/s as before. The time moved into `EndFrame`
       (1.6 -> 11.7 ms): the render thread waits in Present on frame
       generation's presenter, which waits on the GPU fence and its pacing,
       and the "FPSLimiter" timestamp region (the limiter is off) grew from
       0.2-0.45 to 2.7 ms of GPU time, an idle gap between submissions.
       So recording no longer limits FSR; frame generation's cross-thread
       fence round trip through the host does. lyon-d3d12cost: a direct
       `CreateCommandList` + `Close` + `Release` 88 -> 45 us, the rest
       unchanged; lyon-d3dtest passes. Left off by default until CPU-bound
       D3D12 games without frame generation show what it is worth.
     - Frame generation's round trip, traced (2026-12-22; virglrenderer
       patch 0008's `NPT_TRACE_DIR` beside `LYON_VK_TRACE_DIR`, executor
       on, vsync off, 67.7 frames/s; `tests/host/fg-timeline`). All of
       FSR's queues come on ring 1: the game's (one `ExecuteCommandLists`
       of 17 lists a frame, then one of 1) and frame generation's two (one
       waiting on the game's fence, then its present queue, whose work is
       the interpolation and composition, 1.2-1.7 ms of GPU). Ring 2 only
       carries the event gate waits that hold each guest submission's
       virtio fence until its host fence completes. Per frame (1,151
       frames, medians): a 15.8 ms cycle = the game frame on the GPU
       10.8 ms + frame generation's GPU work after it 2.8 ms + the GPU idle
       2.2 ms, all in series. The game frame's GPU time is the scene's:
       it rises along the benchmark's camera path from 7 to 11.5 ms while
       the other two stay flat. The fence round trip itself is short: the
       poller publishes a fence 45-75 us after the GPU completes it, and
       frame generation's next commands are read 60-130 us after that.
       The idle is the game recording its next frame once frame
       generation's work has completed (0.9 ms from the last present-fence
       publish to the frame's `ExecuteCommandLists` being read), then the
       executor finishing that frame's replay (1.2 ms from read to run).
       So the levers left on the host are the replay lag (spread a frame's
       lists over several executor threads, since lists record
       independently) and ~0.3 ms of polling latency inside frame
       generation's chain; the rest is the GPU and the program's own
       one-frame-in-flight design.
     - Command lists replayed on worker threads (virglrenderer patch 0009,
       `NPT_RING_EXEC_WORKERS=N`, off by default, 2026-12-22): the
       executor hands each list's commands to the worker of its allocator
       and waits for the workers only before `ExecuteCommandLists`,
       descriptor writes and other commands that could see their work (see
       architecture.md). Getting every list onto a worker took three
       fixes, each found with `NPT_RING_EXEC_STATS=1` (unbound commands by
       type) and `NPT_RING_EXEC_DEBUG=1` (each unbound list's binding
       history): FSR's `ExecuteCommandLists` Resets lists created ahead
       of it before their first command, and a `COM_RELEASE` need not end
       a list, since a guest id holds one reference per `QueryInterface`
       that answered with it. Then, with the commands split evenly and
       none unbound: FSR (no vsync, default GPU power profile) 48.8
       frames/s with two workers against 67.9 with none, and the game
       pass on the GPU 3.8 -> 7.2 ms, the GPU fed later and in bursts and
       clocking lower. Sampled with no workers, the executor spends ~5%
       of its time in vkd3d-proton's recording; the rest is its own
       per-command cost (`npt_ring_on_done` for every command 10%, the
       parked-list check on every command 4%, decoding and handle
       lookups) and waiting for work, a quarter of a core in all. So the
       replay lag is per-command overhead, which handing commands over
       only adds to. Next: cut that overhead on the single executor.
     - The executor's per-command overhead (virglrenderer patch 0010,
       2026-12-22): the done position published like the head in 0006
       (when the queue runs empty, every 16 KiB, after every command
       while something waits on it, and before `ExecuteCommandLists`)
       instead of after every command with a full fence, and each thread
       remembering the last object it found not parked until another
       list is parked. FSR (no vsync, default GPU power profile): the
       executor's work other than waiting -25%, its CPU 26 -> 21% of a
       core, the render thread's recording 2.7-2.8 -> 1.7-1.9 ms a
       frame, the frame rate the same within the run-to-run spread
       (66-70 frames/s); lyon-d3dtest passes. What remains on the
       executor is its own decoding and dispatch (`npt_context_dispatch_
       one_command` 9%, handle lookups ~5%) and waiting for work; the
       frame stays held by frame generation's serial chain and the GPU.
     - A CPU-bound D3D12 program without frame generation (2026-12-22):
       none was installed (FSR's frame generation is a UI checkbox only,
       and the SDK's other samples are path tracers), so
       `tests/guest/godot-draws`, a Godot 4.8 scene of 8,000 meshes with
       a material each (nothing batched), a shadow-casting light and vsync
       off, at 1920x1000. On D3D12 61-69 frames/s, frame median ~14.7 ms,
       of which Godot's render CPU time 5.8 ms and the GPU 2.1 ms; on
       Venus 70.8. The limit is Godot's main thread in the guest: one
       vCPU at 100% (QEMU's thread for it at 99.6%, the other seven near
       idle), waiting 2% of its time, with neptune_umd.dll's encoding
       5-9% of its samples. The host keeps up: the ring thread ~60% busy
       without the executor, ring thread and executor ~60% each with it.
       Executor off against on: the scene 68.1-69.6 against 61.0-68.9
       frames/s, FSR 68.7-69.7 against 66.3-70.1. So the executor buys
       nothing on either and stays off by default; it pays only where
       the guest waits on replies behind a long replay. Godot's
       separate render thread (`--render-thread separate`) runs the scene
       at ~20 frames/s on D3D12 and Venus alike, Godot's own threading.
     - Huge pages for guest RAM (2026-12-22, `patches/qemu/0020`): QEMU
       advised huge pages on the RAM memfd but mapped it at 4 KiB
       alignment (one page below a 2 MiB boundary on win11), so none of
       the 16 GiB was PMD-mapped. Aligned to 2 MiB, all of it is
       (`ShmemPmdMapped` 16.7 GB). Executor off both times: the Godot
       scene 68.1-69.6 -> 71.3-71.8 frames/s (+4%), p99 18.2-19.6 ->
       16.7-17.8 ms, Godot's render CPU 5.6 -> 5.4 ms; FSR 68.7-69.7 ->
       69.5-69.6 (GPU-bound, unchanged); lyon-d3dtest 0 failed, vsync
       pacing 120.75 frames/s with no late frames. `lyon-ctl doctor` notes
       a host whose shared-memory THP is off. win11 now runs without
       NPT_RING_EXECUTOR.
     - Pinning to one CCD (2026-12-22): tried live with taskset on
       win11's QEMU and render server threads; not adopted. The 7950X's
       CCD0 (CPUs 0-7, 16-23) has the higher CPPC ranks (206-236 against
       166-201), and the host scheduler already runs the whole VM there
       unpinned (the busy vCPU and the ring thread on two cores, the rest
       of CCD1 idle). Godot scene, interleaved: unpinned 71.1-72.6
       frames/s, all on CCD1 70.1-72.2, all on CCD0 66.2-69.4 (run
       earlier, inside the ~3% drift between batches); one vCPU per CCD0
       core with QEMU's and the render server's other threads on their
       SMT siblings 62.4-68.7 with p99 22.6-24.4 ms against ~17-18. So
       lyon-ctl sets no affinity.
     - Shared folders (2026-12-22): `set --share PATH[:ro]`, the system's
       virtiofsd (1.15) as the user (`--sandbox namespace`) beside QEMU's
       vhost-user-fs-pci (last PCI device, only with a share, so no slot
       moves), and in Windows WinFsp 2.2 + virtio-win's viofs driver and
       service, Z:, case-insensitive. virtio-win 0.1.302's viofs failed
       4 of 8 1 GiB reads with STATUS_IN_PAGE_ERROR (zero-copy read buffer
       locked in the DPC's process context; fixed upstream 53579773,
       2026-10-26, unreleased); its driver refuses 0.1.285's service
       (control codes changed), so both are 0.1.285's: 28 of 28 1 GiB
       reads right, 2.3-3.3 GB/s from Z:, 1.3-1.4 to it. 0.1.285's
       service quits on a name over ~256 UTF-8 bytes (RHEL-154517, fixed
       in 0.1.302); Windows restarts it in 1 s. Next: back to the current
       virtio-win's viofs once a release carries 53579773.
3. QEMU 11 (2026-12-21): the 11.2.0 release with `patches/qemu/`. UTM has
   no QEMU 11 yet, so UTM's virtio-gpu changes are ported from its 10.0.12
   with their authors kept; 11.2 already has its async fencing, multiple
   timelines, hostmem region type and scanout bounds checks, and maps blobs
   with `MAP_FIXED`, which unmaps at once, so UTM's deferred unmap isn't
   needed. Left out: UTM's macOS, hvf, PPC and TCTI work, its HDA pacing for
   a busy Mac main loop, and its hostmem scratch RAM (11.2's background RAM
   covers the BAR). lyon's 0001, 0002 and 0005 are upstream or were bugs of
   UTM's tarball; new 0015 marks blob scanouts linear again (10.1 made them
   `DRM_FORMAT_MOD_INVALID`, which lyon-view cannot import). Built and
   smoke-tested in a throwaway VM, then installed (10.0.12 kept in
   `qemu-10.0.12/`). win11 on it: the whole boot drawn, the desktop through
   linear blob scanouts; lyon-d3dtest 0 failed (SM 6.6, vsync 120.88 and
   120.70 frames/s, no late frames); lyon-vktest 0 failed (119.99 frames/s,
   ± 0.43 ms); lyon-frametest seen by the viewer at 8.33 ms ± 0.39–0.53
   (QEMU 10: ± 0.41), every longer gap one of DWM's own; a closed viewer let
   go. Once at boot with frame dumps on: "no gl-unblock within one second"
   and an UpdateDMABUF timeout (1 s): the dumps (0.3 s each) holding the
   viewer's reply, as a boot without dumps had neither. Games rerun on it: Godot 4.8 truck_town and
   volumetric_fog at 120 fps on D3D12 and on Vulkan, no errors; vkQuake's
   timedemo 120.0 fps; Superposition 1080p High fullscreen D3D11, three
   runs: min 73.8/80.0/79.4, average 89.9/96.7/95.7, max 113.9/118.1/119.5
   fps (QEMU 10, one run: 68.0, 97.4, 125.9), so the same average with
   higher minimums; the first run after the upgrade was the slow one. During the
   second Superposition run the guest agent stopped answering (the guest
   itself ran on, port open on its side), as once before on QEMU 10; the
   cause was in QEMU. Its event log: it answered the last status poll of a
   finished call at 23:35:02 and logged nothing after, not even the next
   command. A Windows restart (graceful stop) brought it back.
   Cause: when a client leaves while QEMU is part-way through one of the
   guest's output buffers (it stopped reading, or gave up mid-reply, as
   the TUI does after 2 s and as calls cut off with `timeout` did),
   virtio_serial_close() detaches that buffer instead of giving it back,
   so the guest's write never completes; Windows' qemu-ga waits on each
   write without a timeout (channel-win32.c), so it hangs until a restart.
   A flush after the client left could also leave the port throttled with
   no watch to unthrottle it (11.2 fails such writes with EIO). Upstream
   master is the same. Patch 0019 gives the buffer back as used and drops
   data the port cannot write. Tested with `qga-strand.py` (scratchpad):
   ask for a 256 KiB file read (a 349,587-byte reply, one guest buffer),
   read none, disconnect. On 11.2 QEMU wrote 219,264 bytes, throttled, and
   the agent never answered again; with 0019, 10 of 10 runs throttled the
   same way and the agent answered each time, and again after a
   Superposition run with the TUI polling. Replies over somewhere between
   350 and 700 KB are dropped by the Windows serial driver (qemu-ga gets
   a failed write and goes on), so guest-file-read chunks should stay at
   256 KiB or less.
