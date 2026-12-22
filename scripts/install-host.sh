#!/usr/bin/env bash
# Build lyon-vgpu's host stack into ~/.local/share/lyon-ctl, apart from the
# system and from reims-vgpu:
#
#   host/   DXVK-native (osy/dxvk), vkd3d-proton (osy/vkd3d-proton@neptune),
#           virglrenderer (utmapp/virglrenderer@dev/neptune-next)
#   qemu/   QEMU 11.2.0 with UTM's virtio-gpu changes and lyon's (patches/qemu),
#           linked to host/ by rpath
#   tools/  build-only helpers: widl, gdbus-codegen, a Python venv
#   host/share/guest/  what goes into Windows: the FIFO pacing layer
#
# Sources and build trees live in ~/.cache/lyon-ctl. Nothing is installed
# system-wide and nothing needs root. Re-running rebuilds incrementally.
set -euo pipefail

DATA="${LYON_DATA:-$HOME/.local/share/lyon-ctl}"
CACHE="${LYON_CACHE:-$HOME/.cache/lyon-ctl}"
HOST="$DATA/host"
TOOLS="$DATA/tools"
SRC="$CACHE/src"
BUILD="$CACHE/build"
JOBS="${JOBS:-$(nproc)}"

# Pins. Bump together: virglrenderer's Neptune renderer and the DXVK and
# vkd3d-proton forks share the directx-native contract.
DXVK_REPO=https://github.com/osy/dxvk.git
DXVK_COMMIT=a2d7cdf0fa8999390788539acb4fa58906e3ae72
VKD3D_REPO=https://github.com/osy/vkd3d-proton.git
VKD3D_COMMIT=074694ea4b47f47963f07eeaeaa25b5ff05a5a5a
# vkd3d-proton's DXIL translator, ahead of the fork's pin (7ecda135): the pin
# turns some DXIL (Godot's, from Mesa's NIR-to-DXIL) into unstructured SPIR-V
# that crashes RADV. Its C API only grew, so the fork builds unchanged.
DXIL_SPIRV_REPO=https://github.com/HansKristian-Work/dxil-spirv.git
DXIL_SPIRV_COMMIT=5544e4080ad9d13863be6c2809b627a183d99c6e
VIRGL_REPO=https://github.com/utmapp/virglrenderer.git
VIRGL_COMMIT=dd0652b13e589c4c124ea79123a3adcd85173f4f   # macos-next; matches viogpu3d v0.6 (UTM 5.0.9)
# The release tarball, signed by QEMU's release key (CEAC C9E1 5534 EBAB
# B82D  3FA0 3353 C9CE F108 B584), carries the subprojects meson needs.
QEMU_VERSION=11.2.0
QEMU_TARBALL=https://download.qemu.org/qemu-$QEMU_VERSION.tar.xz
QEMU_SHA256=baae6eac4a6dbeffaff194e23f0fe7f72514480071bb2d0f0e9b70c3b4aaded5
WINE_REPO=https://gitlab.winehq.org/wine/wine.git      # widl only
WINE_TAG=wine-12.0-rc3
GLIB_REPO=https://gitlab.gnome.org/GNOME/glib.git      # gdbus-codegen only
GLIB_TAG="$(pkg-config --modversion glib-2.0)"

log() { printf '\033[1m==> %s\033[0m\n' "$*"; }

need() {
  local missing=()
  for t in "$@"; do command -v "$t" >/dev/null || missing+=("$t"); done
  if ((${#missing[@]})); then
    echo "missing tools: ${missing[*]}" >&2
    exit 1
  fi
}

# Clone or update $dir to $commit, with submodules.
checkout() {
  local repo=$1 commit=$2 dir=$3
  if [[ ! -e $dir/.git ]]; then  # a file in a submodule
    git clone -q "$repo" "$dir"
  fi
  if ! git -C "$dir" cat-file -e "$commit^{commit}" 2>/dev/null; then
    git -C "$dir" fetch -q "$repo" "$commit" || git -C "$dir" fetch -q --all
  fi
  git -C "$dir" -c advice.detachedHead=false checkout -q "$commit"
  git -C "$dir" submodule update -q --init --recursive
}

need git gcc g++ ninja pkg-config glslangValidator curl uv bison flex clang lld-link llvm-dlltool
mkdir -p "$SRC" "$BUILD" "$HOST" "$TOOLS/bin"

log "build tools"
[[ -x $TOOLS/pyenv/bin/python ]] || uv venv -q "$TOOLS/pyenv"
uv pip install -q -p "$TOOLS/pyenv/bin/python" meson pyyaml mako packaging virt-firmware
export PATH="$TOOLS/pyenv/bin:$TOOLS/bin:$PATH"
export PKG_CONFIG_PATH="$HOST/lib/pkgconfig"

if [[ ! -x $TOOLS/bin/widl ]]; then
  [[ -d $SRC/wine ]] || git clone -q --depth 1 -b "$WINE_TAG" "$WINE_REPO" "$SRC/wine"
  mkdir -p "$BUILD/wine-tools"
  (cd "$BUILD/wine-tools" &&
    "$SRC/wine/configure" -q --enable-win64 --without-x --without-freetype \
      --disable-tests --without-gnutls --without-mingw &&
    make -j"$JOBS" tools/widl/widl)
  cp "$BUILD/wine-tools/tools/widl/widl" "$TOOLS/bin/"
fi

if ! command -v gdbus-codegen >/dev/null; then
  [[ -d $SRC/glib ]] || git clone -q --depth 1 -b "$GLIB_TAG" "$GLIB_REPO" "$SRC/glib"
  cg="$SRC/glib/gio/gdbus-2.0/codegen"
  mkdir -p "$TOOLS/share/glib-2.0/codegen"
  cp "$cg"/*.py "$TOOLS/share/glib-2.0/codegen/"
  IFS=. read -r gmaj gmin _ <<<"$GLIB_TAG"
  sed -e "s/@VERSION@/$GLIB_TAG/" -e "s/@MAJOR_VERSION@/$gmaj/" \
      -e "s/@MINOR_VERSION@/$gmin/" "$cg/config.py.in" \
      >"$TOOLS/share/glib-2.0/codegen/config.py"
  sed -e "s|@PYTHON@|/usr/bin/env python3|" -e "s|@DATADIR@|$TOOLS/share|" \
      "$cg/gdbus-codegen.in" >"$TOOLS/bin/gdbus-codegen"
  chmod +x "$TOOLS/bin/gdbus-codegen"
fi

# lyon's own fixes in patches/<name>/, on top of a source tree. Each applies
# once: a patch whose subject is already in the history is skipped.
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
apply_patches() {
  local src=$1 dir=$REPO/patches/$2 p subject
  for p in "$dir"/*.patch; do
    [[ -e $p ]] || continue
    # git mailinfo unfolds a long Subject: header and drops "[PATCH]".
    subject="$(git -C "$src" mailinfo /dev/null /dev/null < "$p" | sed -n 's/^Subject: //p')"
    # grep -q would stop at the match and fail git log with SIGPIPE (pipefail).
    if ! git -C "$src" log --format=%s | grep -xF -- "$subject" >/dev/null; then
      git -C "$src" -c user.name=lyon -c user.email=lyon@localhost am -q --3way "$p"
    fi
  done
}

meson_build() {
  local name=$1 src=$2; shift 2
  if [[ ! -f $BUILD/$name/build.ninja ]]; then
    meson setup "$BUILD/$name" "$src" --buildtype=release --prefix="$HOST" "$@"
  fi
  ninja -C "$BUILD/$name"
  ninja -C "$BUILD/$name" install >/dev/null
}

log "DXVK-native ($DXVK_COMMIT)"
checkout "$DXVK_REPO" "$DXVK_COMMIT" "$SRC/dxvk"
apply_patches "$SRC/dxvk" dxvk
# $ORIGIN: virglrenderer dlopens these by path, and they must find their
# siblings (libdxvk_d3d11 needs libdxvk_dxgi; vkd3d's d3d12 dlopens d3d12core).
ORIGIN_RPATH=(-Dc_link_args='-Wl,-rpath,$ORIGIN' -Dcpp_link_args='-Wl,-rpath,$ORIGIN')
meson_build dxvk "$SRC/dxvk" -Denable_d3d8=false -Denable_d3d9=false -Dnative_headless=true "${ORIGIN_RPATH[@]}"

log "vkd3d-proton ($VKD3D_COMMIT)"
checkout "$VKD3D_REPO" "$VKD3D_COMMIT" "$SRC/vkd3d-proton"
apply_patches "$SRC/vkd3d-proton" vkd3d-proton
checkout "$DXIL_SPIRV_REPO" "$DXIL_SPIRV_COMMIT" "$SRC/vkd3d-proton/subprojects/dxil-spirv"
meson_build vkd3d-proton "$SRC/vkd3d-proton" "${ORIGIN_RPATH[@]}"

log "virglrenderer ($VIRGL_COMMIT)"
checkout "$VIRGL_REPO" "$VIRGL_COMMIT" "$SRC/virglrenderer"
apply_patches "$SRC/virglrenderer" virglrenderer
meson_build virglrenderer "$SRC/virglrenderer" -Dvenus=true -Dneptune=true -Dtests=false

log "Vulkan layer: guest GPU work at low priority"
# host/vk-priority: loaded into the render servers only, through
# VK_ADD_IMPLICIT_LAYER_PATH in QEMU's environment (lyon-ctl sets it).
mkdir -p "$HOST/share/vulkan/implicit_layer.d"
gcc -shared -fPIC -O2 -Wall -Wextra -fvisibility=hidden \
  -I"$SRC/dxvk/include/vulkan/include" \
  -o "$HOST/lib/liblyon_vk_priority.so" "$REPO/host/vk-priority/lyon_vk_priority.c" -lpthread
sed "s#@LIBRARY@#$HOST/lib/liblyon_vk_priority.so#" \
  "$REPO/host/vk-priority/VK_LAYER_LYON_low_priority.json.in" \
  > "$HOST/share/vulkan/implicit_layer.d/VK_LAYER_LYON_low_priority.json"

# guest/vk-pacing: built for Windows with clang and lld-link (no C runtime),
# put into the guest by lyon-ctl (setup media, `lyon-ctl tools`).
log "Vulkan layer for Windows: FIFO presents paced to vertical blank"
OUT="$BUILD/guest-tests" WIDL="$TOOLS/bin/widl" "$REPO/scripts/build-guest-tests.sh" >/dev/null
mkdir -p "$HOST/share/guest/vk-pacing"
cp "$BUILD/guest-tests/lyon_vk_pacing.dll" "$REPO/guest/vk-pacing/VK_LAYER_LYON_fifo_pacing.json" \
  "$REPO/guest/vk-pacing/install.ps1" "$HOST/share/guest/vk-pacing/"

log "QEMU $QEMU_VERSION"
qsrc="$SRC/qemu-$QEMU_VERSION"
if [[ ! -d $qsrc/.git ]]; then
  mkdir -p "$SRC/qemu-dl"
  tarball="$SRC/qemu-dl/qemu-$QEMU_VERSION.tar.xz"
  [[ -f $tarball ]] || curl -fsSL -o "$tarball" "$QEMU_TARBALL"
  echo "$QEMU_SHA256  $tarball" | sha256sum -c --quiet
  tar -C "$SRC" -xf "$tarball"
  git -C "$qsrc" init -q
  git -C "$qsrc" add -A
  git -C "$qsrc" -c user.name=lyon -c user.email=lyon@localhost commit -q -m base
fi
# UTM's virtio-gpu changes (Neptune, fencing, refresh_rate, ...), ported to
# QEMU 11 with their authors kept, then lyon's own.
apply_patches "$qsrc" qemu
# A build tree per version: an old one would rebuild its own sources.
qbuild="$BUILD/qemu-$QEMU_VERSION"
if [[ ! -f $qbuild/build.ninja ]]; then
  mkdir -p "$qbuild"
  # Spice is off: our viewer uses -display dbus. -Wno-error keeps a newer
  # GCC's warnings from failing the build.
  (cd "$qbuild" && "$qsrc/configure" --prefix="$DATA/qemu" \
    --target-list=x86_64-softmmu --enable-kvm --enable-opengl \
    --enable-virglrenderer --enable-dbus-display --enable-gtk --enable-sdl \
    --enable-slirp --enable-tpm --enable-libusb --enable-linux-io-uring \
    --disable-spice --disable-docs --disable-werror \
    --extra-cflags=-Wno-error --extra-ldflags="-Wl,-rpath,$HOST/lib")
fi
make -C "$qbuild" -j"$JOBS"
# Another version's install moves aside rather than mixing its files with
# these; it is kept for going back (point qemu/ at it again).
qold="$("$DATA/qemu/bin/qemu-system-x86_64" --version 2>/dev/null |
  sed -n '1s/^QEMU emulator version \([^ ]*\).*/\1/p')" || true
if [[ -n $qold && $qold != "$QEMU_VERSION" ]]; then
  if [[ -e $DATA/qemu-$qold ]]; then
    log "both $DATA/qemu and $DATA/qemu-$qold exist: move one away"
    exit 1
  fi
  mv "$DATA/qemu" "$DATA/qemu-$qold"
  echo "QEMU $qold moved to $DATA/qemu-$qold"
fi
make -C "$qbuild" install >/dev/null

log "done: $DATA/qemu/bin/qemu-system-x86_64"
