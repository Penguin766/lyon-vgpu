#!/usr/bin/env bash
# Builds the guest test programs, Windows programs that check the GPU in the
# guest (tests/guest/):
#   lyon-d3dtest.exe   Direct3D 11 and 12 (Neptune)
#   lyon-d3d12cost.exe what each kind of D3D12 call costs the calling thread
#   lyon-vktest.exe    Vulkan (Venus)
#   lyon-frametest.exe frame timing in the guest (DWM and Present), against lyon-view's
#   lyon-dinputtest.exe the mouse as a DirectInput 8 game reads it
# and lyon_vk_pacing.dll, the guest's FIFO pacing layer (guest/vk-pacing),
# with what install-host.sh already left here: clang, lld-link and
# glslangValidator (the system's), Wine's headers and IDL, the widl
# install-host.sh built, and DXVK's Vulkan headers. No C runtime: the
# programs call Windows only.
#   scripts/build-guest-tests.sh        -> ~/.cache/lyon-ctl/build/guest-tests/*.exe
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
wine=${WINE_SRC:-$HOME/.cache/lyon-ctl/src/wine}
widl=${WIDL:-$HOME/.cache/lyon-ctl/build/wine-tools/tools/widl/widl}
vulkan=${VULKAN_HEADERS:-$HOME/.cache/lyon-ctl/src/dxvk/include/vulkan/include}
out=${OUT:-$HOME/.cache/lyon-ctl/build/guest-tests}
for t in clang lld-link llvm-dlltool glslangValidator; do
  command -v "$t" >/dev/null || { echo "build-guest-tests: needs $t" >&2; exit 1; }
done
[[ -x $widl && -d $wine/include ]] ||
  { echo "build-guest-tests: needs Wine's source and widl (scripts/install-host.sh)" >&2; exit 1; }
[[ -f $vulkan/vulkan/vulkan.h ]] ||
  { echo "build-guest-tests: needs the Vulkan headers in DXVK's source (scripts/install-host.sh)" >&2; exit 1; }

mkdir -p "$out/include" "$out/lib" "$out/spv"

# Headers Wine generates from IDL in its own build.
for i in unknwn objidlbase objidl wtypes wtypesbase oaidl ocidl oleidl servprov urlmon propidl msxml \
         dxgicommon dxgiformat dxgitype dxgi dxgi1_2 dxgi1_3 dxgi1_4 d3dcommon d3d11 d3d12 \
         d3d12sdklayers d3d10_1 d3d10 d3d10sdklayers d3d10shader d3d10effect d3d10_1shader \
         d3d11sdklayers d3d12shader; do
  [[ $out/include/$i.h -nt $wine/include/$i.idl ]] ||
    "$widl" -I"$wine/include" -I"$out/include" -h -o "$out/include/$i.h" "$wine/include/$i.idl"
done

# The Vulkan test's shaders, as SPIR-V arrays: shaders/full.vert -> full_vert.h
for s in "$here"/tests/guest/vktest/shaders/*; do
  name=$(basename "$s"); name=${name/./_}
  # it names each file it reads; show its output only when it fails
  log=$(glslangValidator -V --target-env vulkan1.3 --vn "$name" -o "$out/spv/$name.h" "$s" 2>&1) ||
    { echo "$log" >&2; exit 1; }
done

# Import libraries: only what the programs call.
implib() {
  local dll=$1; shift
  { echo "LIBRARY $dll"; echo "EXPORTS"; printf '%s\n' "$@"; } > "$out/lib/${dll%.dll}.def"
  llvm-dlltool -m i386:x86-64 -d "$out/lib/${dll%.dll}.def" -l "$out/lib/${dll%.dll}.lib"
}
implib kernel32.dll CreateFileA WriteFile CloseHandle ExitProcess QueryPerformanceCounter \
  QueryPerformanceFrequency GetModuleHandleA CreateEventA WaitForSingleObject GetCommandLineA lstrcpynA \
  WideCharToMultiByte LoadLibraryA GetProcAddress CreateThread SetEvent CreateFileMappingA MapViewOfFile \
  GetCurrentProcessId GetLastError GetEnvironmentVariableA \
  HeapAlloc HeapFree GetProcessHeap OutputDebugStringA AcquireSRWLockExclusive ReleaseSRWLockExclusive \
  AcquireSRWLockShared ReleaseSRWLockShared InitializeConditionVariable SleepConditionVariableSRW \
  WakeAllConditionVariable SetThreadPriority GetTickCount DisableThreadLibraryCalls \
  Sleep GetSystemTimePreciseAsFileTime GetCurrentThread GetThreadTimes SwitchToThread
implib user32.dll wvsprintfA wsprintfA DefWindowProcA RegisterClassA LoadCursorA AdjustWindowRect \
  CreateWindowExA SetForegroundWindow PeekMessageA TranslateMessage DispatchMessageA DestroyWindow SetProcessDPIAware \
  MonitorFromWindow GetMonitorInfoA GetCursorInfo GetClipCursor GetSystemMetrics ShowCursor GetAsyncKeyState SetWindowTextA
implib gdi32.dll CreateDCA DeleteDC D3DKMTOpenAdapterFromHdc D3DKMTWaitForVerticalBlankEvent D3DKMTCloseAdapter
implib dxgi.dll CreateDXGIFactory1
implib d3d11.dll D3D11CreateDevice
implib d3d12.dll D3D12CreateDevice D3D12SerializeRootSignature
implib d3dcompiler_47.dll D3DCompile
implib dinput8.dll DirectInput8Create

cflags=(--target=x86_64-pc-windows-msvc -O2 -ffreestanding -fms-extensions -mno-stack-arg-probe
  -D_ACRTIMP= -nostdlibinc -I"$out/include" -I"$out/spv" -I"$vulkan" -I"$wine/include/msvcrt" -I"$wine/include"
  -Wno-pragma-pack -Wno-ignored-pragma-intrinsic -Wno-microsoft-anon-tag)
link() {
  local name=$1; shift
  lld-link /nologo /nodefaultlib /entry:start /subsystem:windows /machine:x64 /out:"$out/$name.exe" \
    "$out/$name.obj" "$@"
  echo "$out/$name.exe"
}

clang "${cflags[@]}" -c "$here/tests/guest/d3dtest/lyon-d3dtest.c" -o "$out/lyon-d3dtest.obj"
link lyon-d3dtest "$out"/lib/{kernel32,user32,dxgi,d3d11,d3d12,d3dcompiler_47}.lib

clang "${cflags[@]}" -c "$here/tests/guest/d3d12cost/lyon-d3d12cost.c" -o "$out/lyon-d3d12cost.obj"
link lyon-d3d12cost "$out"/lib/{kernel32,user32,dxgi,d3d12,d3dcompiler_47}.lib

# vulkan-1.dll is loaded at run time, so a guest without it gets a result,
# not a loader error.
clang "${cflags[@]}" -c "$here/tests/guest/vktest/lyon-vktest.c" -o "$out/lyon-vktest.obj"
link lyon-vktest "$out"/lib/{kernel32,user32}.lib

# Frame timing in the guest, to tell its own frame gaps from the display path's.
clang "${cflags[@]}" -c "$here/tests/guest/frametest/lyon-frametest.c" -o "$out/lyon-frametest.obj"
link lyon-frametest "$out"/lib/{kernel32,user32,dxgi,d3d11}.lib

# The mouse as a DirectInput 8 game reads it, and the cursor as lyon-agent sees it.
clang "${cflags[@]}" -c "$here/tests/guest/dinput/lyon-dinputtest.c" -o "$out/lyon-dinputtest.obj"
link lyon-dinputtest "$out"/lib/{kernel32,user32,dinput8}.lib

# A catcher for OutputDebugString output, written to a file as it comes.
clang "${cflags[@]}" -c "$here/tests/guest/odscap/lyon-odscap.c" -o "$out/lyon-odscap.obj"
link lyon-odscap "$out"/lib/{kernel32,user32}.lib

# The FIFO pacing layer: a DLL every Vulkan program in the guest loads.
clang "${cflags[@]}" -c "$here/guest/vk-pacing/lyon_vk_pacing.c" -o "$out/lyon_vk_pacing.obj"
lld-link /nologo /nodefaultlib /dll /entry:DllMain /subsystem:windows /machine:x64 /export:vkNegotiateLoaderLayerInterfaceVersion \
  /out:"$out/lyon_vk_pacing.dll" "$out/lyon_vk_pacing.obj" "$out"/lib/{kernel32,user32,gdi32}.lib
cp "$here/guest/vk-pacing/VK_LAYER_LYON_fifo_pacing.json" "$here/guest/vk-pacing/install.ps1" "$out/"
echo "$out/lyon_vk_pacing.dll"
