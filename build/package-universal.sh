#!/usr/bin/env bash
# Kerno Universal x86-64-v3 Packaging & Bare-Metal Footprint Verification Pipeline
# Produces:
#   1. dist/kerno-universal-x86_64-v3 (Self-contained Universal Intel Coffee Lake+ & AMD Zen 2+ Executable)
#   2. dist/kerno-init-x86_64-v3      (Static musl PID 1 Bare-Metal Init Supervisor)
#   3. dist/kerno-initramfs-x86_64-v3.cpio.gz (& optional bootable UEFI ISO) strictly verified < 180 MB
#   4. dist/SHA256SUMS.txt
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST_DIR="${ROOT_DIR}/dist"
ROOTFS_DIR="${ROOT_DIR}/out/initramfs-root"
MAX_IMAGE_BYTES=$((180 * 1024 * 1024)) # Strict < 180 MB hard invariant
MAX_ML_BYTES=$((1 * 1024 * 1024))      # Strict < 1 MB ML model invariant

rm -rf "${DIST_DIR}" "${ROOTFS_DIR}"
mkdir -p "${DIST_DIR}" "${ROOTFS_DIR}"/{bin,sbin,etc/kerno,proc,sys,dev,dev/pts,dev/shm,dev/hugepages,run,tmp,share/ovmf,var/lib/kerno/vms}

export RUSTFLAGS="-C target-cpu=x86-64-v3 -C lto=fat -C codegen-units=1 -C opt-level=3"

echo "[1/5] Generating pure-Rust GBDT Tri-OS ML model (< 1 MB)..."
cargo run --manifest-path "${ROOT_DIR}/Cargo.toml" \
    --target x86_64-unknown-linux-gnu \
    --release -p kerno-ml --example train_advisor

ML_MODEL_PATH="${ROOT_DIR}/crates/kerno-ml/models/tri_os_advisor.krml"
ML_BYTES=$(stat -c%s "${ML_MODEL_PATH}")
if (( ML_BYTES >= MAX_ML_BYTES )); then
    echo "ERROR: ML model (${ML_BYTES} B) exceeds 1 MB budget!" >&2
    exit 1
fi

echo "[2/5] Compiling Universal x86-64-v3 Workstation Binary (Intel Coffee Lake+ & AMD Zen 2+)..."
cargo build --manifest-path "${ROOT_DIR}/Cargo.toml" \
    --target x86_64-unknown-linux-gnu \
    --release -p kerno-ui --bin kerno

cp -f "${ROOT_DIR}/target/x86_64-unknown-linux-gnu/release/kerno" "${DIST_DIR}/kerno-universal-x86_64-v3"
strip --strip-all "${DIST_DIR}/kerno-universal-x86_64-v3" || true
chmod 0755 "${DIST_DIR}/kerno-universal-x86_64-v3"

echo "[3/5] Compiling Static PID 1 Bare-Metal Init Supervisor (kerno-init)..."
if rustup target list --installed | grep -qx "x86_64-unknown-linux-musl" && command -v musl-gcc >/dev/null 2>&1; then
    RUSTFLAGS="-C target-cpu=x86-64-v3 -C lto=fat -C codegen-units=1 -C opt-level=3 -C target-feature=+crt-static" \
        cargo build --manifest-path "${ROOT_DIR}/Cargo.toml" \
        --target x86_64-unknown-linux-musl \
        --release -p kerno-init --bin kerno-init
    cp -f "${ROOT_DIR}/target/x86_64-unknown-linux-musl/release/kerno-init" "${DIST_DIR}/kerno-init-x86_64-v3"
else
    cargo build --manifest-path "${ROOT_DIR}/Cargo.toml" \
        --target x86_64-unknown-linux-gnu \
        --release -p kerno-init --bin kerno-init
    cp -f "${ROOT_DIR}/target/x86_64-unknown-linux-gnu/release/kerno-init" "${DIST_DIR}/kerno-init-x86_64-v3"
fi
strip --strip-all "${DIST_DIR}/kerno-init-x86_64-v3" || true
chmod 0755 "${DIST_DIR}/kerno-init-x86_64-v3"

echo "[4/5] Assembling Zero-Distro PID 1 Bare-Metal Initramfs..."
cp -f "${DIST_DIR}/kerno-init-x86_64-v3" "${ROOTFS_DIR}/init"
cp -f "${DIST_DIR}/kerno-universal-x86_64-v3" "${ROOTFS_DIR}/bin/kerno"
cp -f "${ML_MODEL_PATH}" "${ROOTFS_DIR}/etc/kerno/tri_os_advisor.krml"

# Include stripped qemu-system-x86_64, qemu-img, swtpm, and OVMF if staged in KERNO_BUNDLE_DIR
if [[ -n "${KERNO_BUNDLE_DIR:-}" && -d "${KERNO_BUNDLE_DIR}" ]]; then
    for tool in qemu-system-x86_64 qemu-img swtpm; do
        if [[ -f "${KERNO_BUNDLE_DIR}/bin/${tool}" ]]; then
            cp -f "${KERNO_BUNDLE_DIR}/bin/${tool}" "${ROOTFS_DIR}/bin/${tool}"
        fi
    done
    if [[ -f "${KERNO_BUNDLE_DIR}/share/ovmf/OVMF_CODE.fd" ]]; then
        cp -f "${KERNO_BUNDLE_DIR}/share/ovmf/OVMF_CODE.fd" "${ROOTFS_DIR}/share/ovmf/OVMF_CODE.fd"
    fi
elif command -v qemu-img >/dev/null 2>&1; then
    cp -f "$(command -v qemu-img)" "${ROOTFS_DIR}/bin/qemu-img"
    strip --strip-unneeded "${ROOTFS_DIR}/bin/qemu-img" 2>/dev/null || true
fi

if command -v cpio >/dev/null 2>&1; then
    (
        cd "${ROOTFS_DIR}"
        find . -print0 | LC_ALL=C sort -z | cpio --null -o -H newc --quiet | gzip -9 > "${DIST_DIR}/kerno-initramfs-x86_64-v3.cpio.gz"
    )
    INITRAMFS_BYTES=$(stat -c%s "${DIST_DIR}/kerno-initramfs-x86_64-v3.cpio.gz")
    if (( INITRAMFS_BYTES >= MAX_IMAGE_BYTES )); then
        echo "ERROR: Bare-metal initramfs (${INITRAMFS_BYTES} B) exceeds 180 MB budget!" >&2
        exit 1
    fi
fi

# Optionally assemble hybrid UEFI bootable ISO when xorriso is installed
if command -v xorriso >/dev/null 2>&1 && [[ -f "${DIST_DIR}/kerno-initramfs-x86_64-v3.cpio.gz" ]]; then
    ISO_STAGE="${ROOT_DIR}/out/iso-root"
    rm -rf "${ISO_STAGE}"
    mkdir -p "${ISO_STAGE}/boot" "${ISO_STAGE}/EFI/BOOT"
    cp -f "${DIST_DIR}/kerno-initramfs-x86_64-v3.cpio.gz" "${ISO_STAGE}/boot/kerno-initramfs.cpio.gz"
    cp -f "${ROOT_DIR}/build/kernel/kerno-kvm-x86_64-v3.config" "${ISO_STAGE}/boot/kernel.config"
    if [[ -n "${KERNO_BZIMAGE_EFI:-}" && -f "${KERNO_BZIMAGE_EFI}" ]]; then
        cp -f "${KERNO_BZIMAGE_EFI}" "${ISO_STAGE}/EFI/BOOT/BOOTX64.EFI"
    fi
    xorriso -as mkisofs \
        -V "KERNO_X86_64_V3" \
        -J -R \
        -o "${DIST_DIR}/kerno-baremetal-x86_64-v3.iso" \
        "${ISO_STAGE}" >/dev/null 2>&1
    ISO_BYTES=$(stat -c%s "${DIST_DIR}/kerno-baremetal-x86_64-v3.iso")
    if (( ISO_BYTES >= MAX_IMAGE_BYTES )); then
        echo "ERROR: Bare-metal ISO (${ISO_BYTES} B) exceeds 180 MB budget!" >&2
        exit 1
    fi
fi

echo "[5/5] Generating SHA256SUMS.txt and executing binary smoke checks..."
"${DIST_DIR}/kerno-universal-x86_64-v3" --check-cpu
"${DIST_DIR}/kerno-init-x86_64-v3" --verify-boot-plan

(
    cd "${DIST_DIR}"
    sha256sum kerno-* > SHA256SUMS.txt
)

echo "=== KERNO UNIVERSAL x86-64-v3 ARTIFACTS READY ==="
ls -lh "${DIST_DIR}"
cat "${DIST_DIR}/SHA256SUMS.txt"
