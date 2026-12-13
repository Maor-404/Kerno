use crate::cpuid::{CoreDescriptor, CoreType, CpuFeatures, CpuProbe, CpuVendor, GateMode};
use crate::iommu::{IommuProbe, PciGpuDevice, classify_macos_metal_gpu};
use crate::memory::MemoryProbe;
use crate::storage::{BlockDeviceInfo, DiskMediaKind, StorageProbe};
use crate::{HardwareReport, KvmRuntimeProbe};

fn full_v3_features(vmx: bool, svm: bool, ept: bool, npt: bool, hybrid_pe: bool) -> CpuFeatures {
    CpuFeatures {
        sse4_1: true,
        sse4_2: true,
        popcnt: true,
        cx16: true,
        movbe: true,
        f16c: true,
        fma: true,
        avx: true,
        avx2: true,
        bmi1: true,
        bmi2: true,
        lzcnt: true,
        osxsave: true,
        pdpe1gb: true,
        invtsc: true,
        vmx,
        svm,
        ept,
        npt,
        hybrid_pe,
        hypervisor_present: false,
    }
}

/// Deterministic fixture: Intel Core i7-8700K (Coffee Lake 8th Gen, 6C/12T) + 32 GB RAM + AMD RX 6800 XT (IOMMU isolated).
pub fn intel_coffee_lake_rx6800_workstation() -> HardwareReport {
    let topology: Vec<CoreDescriptor> = (0..12)
        .map(|id| CoreDescriptor {
            logical_id: id,
            physical_core_id: id % 6,
            socket_id: 0,
            ccd_or_l3_group: 0,
            core_type: CoreType::Standard,
        })
        .collect();

    let cpu = CpuProbe {
        vendor: CpuVendor::Intel,
        brand_string: "Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz".to_string(),
        family: 6,
        model: 158,
        stepping: 10,
        physical_cores: 6,
        logical_threads: 12,
        sockets: 1,
        ccd_count: 1,
        max_cores_per_ccd: 6,
        features: full_v3_features(true, false, true, false, false),
        topology,
    };

    let (gpu_name, macos_metal) = classify_macos_metal_gpu(0x1002, 0x73bf);
    let gate = cpu.evaluate_gate(GateMode::StrictBareMetal, true);

    HardwareReport {
        cpu,
        memory: MemoryProbe {
            total_mb: 32_768,
            available_mb: 30_900,
            free_mb: 29_500,
            swap_total_mb: 0,
            hugepage_size_kb: 2048,
            hugepages_total: 8192,
            hugepages_free: 8192,
            hugepages_reserved: 0,
            hugetlbfs_mounted: true,
            self_rss_kb: 14_200,
        },
        storage: StorageProbe {
            pool_path: "/var/lib/kerno/vms".to_string(),
            pool_total_bytes: 1_000_000_000_000,
            pool_free_bytes: 820_000_000_000,
            io_uring_available: true,
            has_nvme: true,
            has_ssd: true,
            devices: vec![BlockDeviceInfo {
                name: "nvme0n1".to_string(),
                model: "Samsung SSD 990 PRO 1TB".to_string(),
                media: DiskMediaKind::Nvme,
                size_bytes: 1_000_000_000_000,
                supports_discard: true,
            }],
        },
        iommu: IommuProbe {
            iommu_active: true,
            vfio_pci_available: true,
            group_count: 18,
            gpus: vec![PciGpuDevice {
                bdf: "0000:01:00.0".to_string(),
                vendor_id: 0x1002,
                device_id: 0x73bf,
                class_code: 0x030000,
                display_name: gpu_name,
                kernel_driver: Some("vfio-pci".to_string()),
                iommu_group: Some(14),
                iommu_group_isolated: true,
                companion_audio_bdf: Some("0000:01:00.1".to_string()),
                macos_metal,
            }],
        },
        kvm: KvmRuntimeProbe {
            kvm_device_present: true,
            kvm_ignore_msrs: true,
            qemu_binary: Some("/bin/qemu-system-x86_64".to_string()),
            qemu_img_binary: Some("/bin/qemu-img".to_string()),
            swtpm_binary: Some("/bin/swtpm".to_string()),
            ovmf_code_path: Some("/share/ovmf/OVMF_CODE.fd".to_string()),
        },
        gate,
    }
}

/// Deterministic fixture: Intel Core i9-13900K (Hybrid 8P+16E) + 64 GB RAM + NVIDIA RTX 4090 (Windows/Linux VFIO ready, macOS Metal unsupported).
pub fn intel_raptor_lake_rtx4090_workstation() -> HardwareReport {
    let mut topology = Vec::new();
    for id in 0..16 {
        topology.push(CoreDescriptor {
            logical_id: id,
            physical_core_id: id / 2,
            socket_id: 0,
            ccd_or_l3_group: 0,
            core_type: CoreType::IntelPerformance,
        });
    }
    for id in 16..32 {
        topology.push(CoreDescriptor {
            logical_id: id,
            physical_core_id: 8 + (id - 16),
            socket_id: 0,
            ccd_or_l3_group: 0,
            core_type: CoreType::IntelEfficient,
        });
    }

    let cpu = CpuProbe {
        vendor: CpuVendor::Intel,
        brand_string: "13th Gen Intel(R) Core(TM) i9-13900K".to_string(),
        family: 6,
        model: 183,
        stepping: 1,
        physical_cores: 24,
        logical_threads: 32,
        sockets: 1,
        ccd_count: 1,
        max_cores_per_ccd: 24,
        features: full_v3_features(true, false, true, false, true),
        topology,
    };

    let (gpu_name, macos_metal) = classify_macos_metal_gpu(0x10de, 0x2684);
    let gate = cpu.evaluate_gate(GateMode::StrictBareMetal, true);

    HardwareReport {
        cpu,
        memory: MemoryProbe {
            total_mb: 65_536,
            available_mb: 62_000,
            free_mb: 60_000,
            swap_total_mb: 0,
            hugepage_size_kb: 2048,
            hugepages_total: 16384,
            hugepages_free: 16384,
            hugepages_reserved: 0,
            hugetlbfs_mounted: true,
            self_rss_kb: 15_100,
        },
        storage: StorageProbe {
            pool_path: "/var/lib/kerno/vms".to_string(),
            pool_total_bytes: 2_000_000_000_000,
            pool_free_bytes: 1_650_000_000_000,
            io_uring_available: true,
            has_nvme: true,
            has_ssd: true,
            devices: vec![BlockDeviceInfo {
                name: "nvme0n1".to_string(),
                model: "WD_BLACK SN850X 2TB".to_string(),
                media: DiskMediaKind::Nvme,
                size_bytes: 2_000_000_000_000,
                supports_discard: true,
            }],
        },
        iommu: IommuProbe {
            iommu_active: true,
            vfio_pci_available: true,
            group_count: 24,
            gpus: vec![PciGpuDevice {
                bdf: "0000:01:00.0".to_string(),
                vendor_id: 0x10de,
                device_id: 0x2684,
                class_code: 0x030000,
                display_name: gpu_name,
                kernel_driver: Some("vfio-pci".to_string()),
                iommu_group: Some(12),
                iommu_group_isolated: true,
                companion_audio_bdf: Some("0000:01:00.1".to_string()),
                macos_metal,
            }],
        },
        kvm: KvmRuntimeProbe {
            kvm_device_present: true,
            kvm_ignore_msrs: true,
            qemu_binary: Some("/bin/qemu-system-x86_64".to_string()),
            qemu_img_binary: Some("/bin/qemu-img".to_string()),
            swtpm_binary: Some("/bin/swtpm".to_string()),
            ovmf_code_path: Some("/share/ovmf/OVMF_CODE.fd".to_string()),
        },
        gate,
    }
}

/// Deterministic fixture: AMD Ryzen 9 3900X (Zen 2, 12C/24T across 2 CCDs) + 32 GB RAM + AMD RX 580 Polaris.
pub fn amd_zen2_ryzen_rx580_workstation() -> HardwareReport {
    let topology: Vec<CoreDescriptor> = (0..24)
        .map(|id| {
            let phys = id % 12;
            CoreDescriptor {
                logical_id: id,
                physical_core_id: phys,
                socket_id: 0,
                ccd_or_l3_group: if phys < 6 { 0 } else { 1 },
                core_type: CoreType::Standard,
            }
        })
        .collect();

    let cpu = CpuProbe {
        vendor: CpuVendor::Amd,
        brand_string: "AMD Ryzen 9 3900X 12-Core Processor".to_string(),
        family: 23,
        model: 113,
        stepping: 0,
        physical_cores: 12,
        logical_threads: 24,
        sockets: 1,
        ccd_count: 2,
        max_cores_per_ccd: 6,
        features: full_v3_features(false, true, false, true, false),
        topology,
    };

    let (gpu_name, macos_metal) = classify_macos_metal_gpu(0x1002, 0x67df);
    let gate = cpu.evaluate_gate(GateMode::StrictBareMetal, true);

    HardwareReport {
        cpu,
        memory: MemoryProbe {
            total_mb: 32_768,
            available_mb: 31_000,
            free_mb: 30_200,
            swap_total_mb: 0,
            hugepage_size_kb: 2048,
            hugepages_total: 8192,
            hugepages_free: 8192,
            hugepages_reserved: 0,
            hugetlbfs_mounted: true,
            self_rss_kb: 13_800,
        },
        storage: StorageProbe {
            pool_path: "/var/lib/kerno/vms".to_string(),
            pool_total_bytes: 1_000_000_000_000,
            pool_free_bytes: 740_000_000_000,
            io_uring_available: true,
            has_nvme: true,
            has_ssd: true,
            devices: vec![BlockDeviceInfo {
                name: "nvme0n1".to_string(),
                model: "Sabrent Rocket 4.0 1TB".to_string(),
                media: DiskMediaKind::Nvme,
                size_bytes: 1_000_000_000_000,
                supports_discard: true,
            }],
        },
        iommu: IommuProbe {
            iommu_active: true,
            vfio_pci_available: true,
            group_count: 22,
            gpus: vec![PciGpuDevice {
                bdf: "0000:0a:00.0".to_string(),
                vendor_id: 0x1002,
                device_id: 0x67df,
                class_code: 0x030000,
                display_name: gpu_name,
                kernel_driver: Some("vfio-pci".to_string()),
                iommu_group: Some(16),
                iommu_group_isolated: true,
                companion_audio_bdf: Some("0000:0a:00.1".to_string()),
                macos_metal,
            }],
        },
        kvm: KvmRuntimeProbe {
            kvm_device_present: true,
            kvm_ignore_msrs: true,
            qemu_binary: Some("/bin/qemu-system-x86_64".to_string()),
            qemu_img_binary: Some("/bin/qemu-img".to_string()),
            swtpm_binary: Some("/bin/swtpm".to_string()),
            ovmf_code_path: Some("/share/ovmf/OVMF_CODE.fd".to_string()),
        },
        gate,
    }
}

/// Deterministic fixture: Low-RAM AMD Zen 3 Mini-PC (4C/8T, 4 GB RAM, no discrete VFIO GPU).
pub fn amd_zen3_low_ram_minipc() -> HardwareReport {
    let topology: Vec<CoreDescriptor> = (0..8)
        .map(|id| CoreDescriptor {
            logical_id: id,
            physical_core_id: id % 4,
            socket_id: 0,
            ccd_or_l3_group: 0,
            core_type: CoreType::Standard,
        })
        .collect();

    let cpu = CpuProbe {
        vendor: CpuVendor::Amd,
        brand_string: "AMD Ryzen 3 5300U".to_string(),
        family: 25,
        model: 104,
        stepping: 1,
        physical_cores: 4,
        logical_threads: 8,
        sockets: 1,
        ccd_count: 1,
        max_cores_per_ccd: 4,
        features: full_v3_features(false, true, false, true, false),
        topology,
    };

    let gate = cpu.evaluate_gate(GateMode::StrictBareMetal, true);

    HardwareReport {
        cpu,
        memory: MemoryProbe {
            total_mb: 4_096,
            available_mb: 3_500,
            free_mb: 3_200,
            swap_total_mb: 0,
            hugepage_size_kb: 2048,
            hugepages_total: 1024,
            hugepages_free: 1024,
            hugepages_reserved: 0,
            hugetlbfs_mounted: true,
            self_rss_kb: 12_400,
        },
        storage: StorageProbe {
            pool_path: "/var/lib/kerno/vms".to_string(),
            pool_total_bytes: 128_000_000_000,
            pool_free_bytes: 64_000_000_000,
            io_uring_available: true,
            has_nvme: false,
            has_ssd: true,
            devices: vec![BlockDeviceInfo {
                name: "sda".to_string(),
                model: "Crucial MX500 128GB".to_string(),
                media: DiskMediaKind::Ssd,
                size_bytes: 128_000_000_000,
                supports_discard: true,
            }],
        },
        iommu: IommuProbe {
            iommu_active: false,
            vfio_pci_available: false,
            group_count: 0,
            gpus: vec![],
        },
        kvm: KvmRuntimeProbe {
            kvm_device_present: true,
            kvm_ignore_msrs: true,
            qemu_binary: Some("/bin/qemu-system-x86_64".to_string()),
            qemu_img_binary: Some("/bin/qemu-img".to_string()),
            swtpm_binary: Some("/bin/swtpm".to_string()),
            ovmf_code_path: Some("/share/ovmf/OVMF_CODE.fd".to_string()),
        },
        gate,
    }
}

/// Deterministic fixture: Legacy pre-AVX2 Intel Sandy Bridge CPU (fails x86-64-v3 CPUID gate).
pub fn legacy_non_v3_sandy_bridge() -> HardwareReport {
    let mut features = full_v3_features(true, false, true, false, false);
    features.avx2 = false;
    features.bmi1 = false;
    features.bmi2 = false;
    features.fma = false;
    features.movbe = false;
    features.lzcnt = false;

    let cpu = CpuProbe {
        vendor: CpuVendor::Intel,
        brand_string: "Intel(R) Core(TM) i5-2500K CPU @ 3.30GHz".to_string(),
        family: 6,
        model: 42,
        stepping: 7,
        physical_cores: 4,
        logical_threads: 4,
        sockets: 1,
        ccd_count: 1,
        max_cores_per_ccd: 4,
        features,
        topology: (0..4)
            .map(|id| CoreDescriptor {
                logical_id: id,
                physical_core_id: id,
                socket_id: 0,
                ccd_or_l3_group: 0,
                core_type: CoreType::Standard,
            })
            .collect(),
    };

    let gate = cpu.evaluate_gate(GateMode::StrictBareMetal, true);

    HardwareReport {
        cpu,
        memory: MemoryProbe {
            total_mb: 8_192,
            available_mb: 7_200,
            free_mb: 7_000,
            swap_total_mb: 0,
            hugepage_size_kb: 2048,
            hugepages_total: 0,
            hugepages_free: 0,
            hugepages_reserved: 0,
            hugetlbfs_mounted: false,
            self_rss_kb: 12_000,
        },
        storage: StorageProbe::default(),
        iommu: IommuProbe::default(),
        kvm: KvmRuntimeProbe::default(),
        gate,
    }
}
