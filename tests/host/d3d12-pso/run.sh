#!/usr/bin/env bash
# Build each compute shader of a Godot D3D12 shader cache through the host's
# vkd3d-proton (the library Neptune loads), one process per shader, so a
# crash in the driver names its shader instead of stopping the run.
#
#   run.sh CACHE_DIR    CACHE_DIR: a copy of Godot's
#                       %APPDATA%\Godot\app_userdata\<project>\shader_cache
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
lib="${LYON_DATA:-$HOME/.local/share/lyon-ctl}/host/lib"
src="${LYON_CACHE:-$HOME/.cache/lyon-ctl}/src/vkd3d-proton"
bld="${LYON_CACHE:-$HOME/.cache/lyon-ctl}/build/vkd3d-proton"
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT

gcc -O1 -g -o "$work/pso-repro" "$here/pso-repro.c" -I"$src/include" -I"$bld/include" \
  -I"$src/include/private" -L"$lib" -lvkd3d-proton-d3d12 -Wl,-rpath,"$lib" -lpthread
(cd "$1" && find . -name '*.d3d12.cache' -printf '%P\0' | xargs -0 python3 -I "$here/godot-cache-unpack.py" "$work/sh")

for cs in "$work"/sh/*.C.dxil; do
  base=${cs%.C.dxil}; i=${base##*.}
  rs=$(printf '%s.%03d.rs' "${base%.*}" $((10#$i + 1)))
  [[ -f $rs ]] || continue
  if (VKD3D_SHADER_CACHE_PATH=0 VKD3D_DEBUG=none timeout 60 "$work/pso-repro" 1 "$cs" "$rs") >/dev/null 2>&1
  then echo "ok    ${cs##*/}"; else echo "FAIL  ${cs##*/} (exit $?)"; fi
done
