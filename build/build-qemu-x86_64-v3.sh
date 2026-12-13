#!/usr/bin/env bash
# Kerno Custom-Stripped x86-64-v3 QEMU Engine Builder
# Compiles qemu-system-x86_64 + qemu-img strictly for Intel Coffee Lake (8th Gen+) & AMD Zen 2+ (AVX2/FMA/BMI2)
set -euo pipefail

QEMU_VERSION="${QEMU_VERSION:-9.2.2}"
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK_DIR="${WORK_DIR:-${ROOT_DIR}/out/qemu-build}"
STAGE_DIR="${STAGE_DIR:-${ROOT_DIR}/dist/rootfs}"
JOBS="${JOBS:-$(nproc)}"

mkdir -p "${WORK_DIR}" "${STAGE_DIR}/bin"

TARBALL="qemu-${QEMU_VERSION}.tar.xz"
if [[ ! -f "${WORK_DIR}/${TARBALL}" ]]; then
    echo "[kerno-qemu] Downloading QEMU ${QEMU_VERSION}..."
    curl -fL "https://download.qemu.org/${TARBALL}" -o "${WORK_DIR}/${TARBALL}"
fi

if [[ ! -d "${WORK_DIR}/qemu-${QEMU_VERSION}" ]]; then
    tar -xf "${WORK_DIR}/${TARBALL}" -C "${WORK_DIR}"
fi

mkdir -p "${WORK_DIR}/build"
pushd "${WORK_DIR}/build" >/dev/null

export CFLAGS="-O3 -march=x86-64-v3 -flto -pipe"
export CXXFLAGS="-O3 -march=x86-64-v3 -flto -pipe"
export LDFLAGS="-flto -Wl,-O2"

"../qemu-${QEMU_VERSION}/configure" \
    --prefix=/usr \
    --target-list=x86_64-softmmu \
    --enable-kvm \
    --enable-linux-aio \
    --enable-io-uring \
    --enable-lto \
    --enable-tools \
    --disable-docs \
    --disable-gtk \
    --disable-sdl \
    --disable-cocoa \
    --disable-vte \
    --disable-curses \
    --disable-rbd \
    --disable-glusterfs \
    --disable-xen \
    --disable-spice \
    --disable-smartcard \
    --disable-libiscsi \
    --disable-libnfs \
    --disable-debug-info

ninja -j"${JOBS}" qemu-system-x86_64 qemu-img

cp -f qemu-system-x86_64 "${STAGE_DIR}/bin/qemu-system-x86_64"
cp -f qemu-img "${STAGE_DIR}/bin/qemu-img"
strip --strip-unneeded "${STAGE_DIR}/bin/qemu-system-x86_64" "${STAGE_DIR}/bin/qemu-img"

popd >/dev/null

echo "[kerno-qemu] Built stripped x86-64-v3 QEMU engine:"
ls -lh "${STAGE_DIR}/bin/qemu-system-x86_64" "${STAGE_DIR}/bin/qemu-img"
