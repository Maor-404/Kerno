# Kerno — Bare-Metal Type-1 KVM Hypervisor & Native Web 1.0 Workstation

**Kerno** eliminates the bloat of general-purpose host OSes, `libvirt` daemons, and Electron/WebView wrappers. It boots a minimal dual-vendor KVM Linux kernel directly into a static Rust `PID 1` supervisor (`kerno-init`), a 100% native CPU-rendered **Web 1.0 Slint desktop workstation** (`kerno`), and a custom-stripped universal **`x86-64-v3`** QEMU engine optimized for **Intel Coffee Lake (8th Gen+)** and **AMD Zen 2+ (Ryzen / EPYC)** processors.

---

## Core Engineering Invariants

1. **Zero Distro Userland (`PID 1`):** No Alpine, Debian, Ubuntu, Docker, or `systemd`. `kerno-init` mounts `/proc`, `/sys`, `/dev`, `/dev/pts`, `/dev/shm`, `/dev/hugepages`, and `/run`, sets `/sys/module/kvm/parameters/ignore_msrs=1`, enforces the hardware CPUID gate, and launches `kerno` directly on Linux DRM/KMS.
2. **100% Native Rust + Slint CPU Software Renderer:** Zero Chromium, Electron, Tauri, HTML/CSS, or Python. Uses Slint's pure CPU software renderer (`LinuxKMS` dumb-buffer on bare metal; `Winit` softbuffer on desktop dev/CI) so **zero host GPU drivers/OpenGL stacks** occupy the physical GPU—keeping discrete GPUs free for VFIO PCIe passthrough.
3. **Strict Footprint Budget:**
   - Bare-metal bootable hypervisor image: **< 180 MB on disk**.
   - Workstation UI + hypervisor control resident RAM: **< 35 MB RSS**.
   - Embedded pure-Rust Gradient-Boosted Decision Tree ML model (`tri_os_advisor.krml`): **< 32 KB** (`< 1 MB` budget), `< 5 µs` inference, zero Python in training or runtime.
4. **Universal Intel & AMD (`x86-64-v3`) Optimization:**
   - Compiled with `RUSTFLAGS="-C target-cpu=x86-64-v3 -C lto=fat -C codegen-units=1 -C opt-level=3"` (AVX2, FMA, BMI1/BMI2, MOVBE, LZCNT) with zero vendor-locked illegal instructions.
   - Boot-time CPUID gate verifies `x86-64-v3`, `VT-x` (Intel) or `SVM` (AMD), and `EPT`/`NPT`.
   - Defaults VMs to `q35`, `-cpu host,pdpe1gb=on`, `/dev/hugepages`, `aio=io_uring` (`cache=none`), dedicated `iothread0`, `vhost-net`, and 1:1 `sched_setaffinity` vCPU thread pinning (Intel Hybrid P/E-core & AMD Zen single-CCD aware).
5. **Zero Wasted Storage:**
   - All disks default to sparse `qcow2` v3 (`preallocation=off`, `cluster_size=64k`, `discard=unmap`, `detect-zeroes=unmap`).
   - Microsecond binary QCOW2 header + Linux `st_blocks * 512` inspector shows exact **Actual Host Bytes vs. Virtual Cap**, paired with online QMP/QGA `guest-fstrim`, `fallocate(FALLOC_FL_PUNCH_HOLE)` zero-cluster unmapping, snapshots, and `< 256 KB` Copy-on-Write thin VM cloning.

---

## Tri-OS Native Profile Engine (`kerno-vmm`)

| Guest Family | Hardware & QEMU Profile |
| :--- | :--- |
| **Linux Distributions** | `q35` + OVMF UEFI, `virtio-blk-pci` (`iothread0`, `aio=io_uring`), `virtio-net-pci` (`vhost=on`), `virtio-gpu-pci`, `virtio-fs`, `virtio-balloon`, QEMU Guest Agent (`guest-fstrim`). |
| **Windows 10 / 11** | OVMF Secure Boot (`smm=on`), supervised `swtpm` TPM 2.0 Unix socket, Hyper-V enlightenments (`hv_relaxed,hv_vapic,hv_spinlocks=0x1fff,hv_time,hv_vpindex,hv_synic,hv_stimer`), automatic `virtio-win.iso` CD-ROM. |
| **macOS (Monterey → Sequoia / Tahoe)** | Verifies `AVX2` & `kvm.ignore_msrs=1`; configures OpenCore + OVMF + APFS-ready sparse QCOW2 + `isa-applesmc`; handles **Intel** native passthrough and **AMD Zen 2+** `GenuineIntel` CPUID profile cleanly; includes a PCI Vendor/Device **VFIO Apple Metal GPU Compatibility Checker** (identifies supported AMD Polaris/Vega/RDNA 2 GPUs vs. unsupported NVIDIA RTX / AMD RDNA 3+ cards) and displays the mandatory Apple hardware SLA notice. |

---

## Workspace Architecture

- `crates/kerno-probe` — Raw `x86_64` CPUID feature gate, Intel P/E & AMD CCD topology discovery, `/proc/meminfo` & HugePages reader, NVMe/`io_uring` prober, IOMMU group isolation scanner, and PCIe Apple Metal GPU classifier.
- `crates/kerno-ml` — Zero-Python pure-Rust CART Gradient-Boosted Decision Tree trainer, 36-profile Intel/AMD benchmark dataset, `< 32 KB` `.krml` binary serializer, and Tri-OS readiness/resource advisor.
- `crates/kerno-storage` — Sparse 64K QCOW2 v3 creator (via `qemu-img` or built-in pure-Rust QCOW2 v3 writer), zero-fork `st_blocks` inspector, COW thin clones, snapshots, and TRIM/hole-punch compaction pipeline.
- `crates/kerno-vmm` — Direct QMP & QGA Unix-socket client, PPM `P6` framebuffer decoder, universal `x86-64-v3` QEMU CLI builder, `swtpm` supervisor, `sched_setaffinity` vCPU pinner, VFIO `driver_override` manager, and crash-recovery watchdog.
- `crates/kerno-ui` — Pixel-sharp **Web 1.0 / Classic 90s Workstation** native desktop app in `.slint` (`#C0C0C0` surfaces, `2px` 3D bevels, `#000080` title bars, VM Grid, ML Hardware Advisor modal, Storage Trust ledger, Guest Console, and 1-Click Power Mode Deck).
- `crates/kerno-init` — Bare-metal `PID 1` static supervisor.
- `build/` — Minimal dual-vendor KVM kernel fragment (`build/kernel/kerno-kvm-x86_64-v3.config`), stripped `x86-64-v3` QEMU build script (`build/build-qemu-x86_64-v3.sh`), and universal packaging pipeline (`build/package-universal.sh`).

---

## Build, Test & Package

```bash
# Run full unit & Intel/AMD mock-hardware integration test suite
cargo test --workspace

# Retrain & verify the pure-Rust GBDT Tri-OS ML model (< 32 KB)
cargo run -p kerno-ml --example train_advisor

# Build universal x86-64-v3 executable, static PID 1 init, bare-metal initramfs/ISO & SHA256SUMS.txt
./build/package-universal.sh

# Inspect host CPUID x86-64-v3 gate & ML Tri-OS recommendations
./dist/kerno-universal-x86_64-v3 --check-cpu
./dist/kerno-universal-x86_64-v3 --advisor

# Launch the native Web 1.0 Workstation UI (auto-selects LinuxKMS on bare metal or Winit on desktop)
./dist/kerno-universal-x86_64-v3
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
