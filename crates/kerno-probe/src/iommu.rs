use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetalGpuSupport {
    /// Out-of-the-box Apple Metal driver support in macOS Monterey through Sequoia / Tahoe.
    NativeSupported {
        arch_family: String,
        max_macos: String,
        boot_arg_hint: Option<String>,
    },
    /// Supported by Apple Metal when OpenCore spoofs device-id to a sibling SKU.
    SupportedWithSpoof {
        arch_family: String,
        spoof_device_id: u16,
        note: String,
    },
    /// Supported only up to an older macOS release (e.g., NVIDIA Kepler up to Big Sur/Monterey).
    LegacyMacOsOnly {
        arch_family: String,
        max_macos: String,
        note: String,
    },
    /// No Apple Metal driver exists in modern macOS (e.g., NVIDIA RTX 20/30/40/50, AMD RDNA 3/4, Intel Arc).
    Unsupported { arch_family: String, reason: String },
}

impl MetalGpuSupport {
    pub fn is_metal_ready(&self) -> bool {
        matches!(
            self,
            Self::NativeSupported { .. } | Self::SupportedWithSpoof { .. }
        )
    }

    pub fn summary(&self) -> String {
        match self {
            Self::NativeSupported {
                arch_family,
                max_macos,
                boot_arg_hint,
            } => {
                if let Some(arg) = boot_arg_hint {
                    format!("Supported ({arch_family}, <= {max_macos}, boot-args: {arg})")
                } else {
                    format!("Supported ({arch_family}, <= {max_macos})")
                }
            }
            Self::SupportedWithSpoof {
                arch_family,
                spoof_device_id,
                note,
            } => format!("Supported w/ Spoof 0x{spoof_device_id:04x} ({arch_family}: {note})"),
            Self::LegacyMacOsOnly {
                arch_family,
                max_macos,
                note,
            } => format!("Legacy Only ({arch_family}, max {max_macos}: {note})"),
            Self::Unsupported {
                arch_family,
                reason,
            } => format!("Unsupported ({arch_family}: {reason})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PciGpuDevice {
    pub bdf: String,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u32,
    pub display_name: String,
    pub kernel_driver: Option<String>,
    pub iommu_group: Option<u32>,
    pub iommu_group_isolated: bool,
    pub companion_audio_bdf: Option<String>,
    pub macos_metal: MetalGpuSupport,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IommuProbe {
    pub iommu_active: bool,
    pub vfio_pci_available: bool,
    pub group_count: u32,
    pub gpus: Vec<PciGpuDevice>,
}

/// Evaluates exact macOS Apple Metal VFIO GPU passthrough compatibility by PCI Vendor & Device ID.
pub fn classify_macos_metal_gpu(vendor_id: u16, device_id: u16) -> (String, MetalGpuSupport) {
    match vendor_id {
        // AMD / ATI (0x1002)
        0x1002 => classify_amd_gpu(device_id),
        // NVIDIA (0x10de)
        0x10de => classify_nvidia_gpu(device_id),
        // Intel (0x8086)
        0x8086 => classify_intel_gpu(device_id),
        // QEMU / Red Hat / VirtIO virtual GPUs
        0x1234 | 0x1af4 | 0x1b36 => (
            format!("Virtual Display Adapter ({vendor_id:04x}:{device_id:04x})"),
            MetalGpuSupport::Unsupported {
                arch_family: "Virtual Framebuffer".to_string(),
                reason: "Software VESA framebuffer only; no Apple Metal 3D acceleration"
                    .to_string(),
            },
        ),
        _ => (
            format!("PCI Display Controller ({vendor_id:04x}:{device_id:04x})"),
            MetalGpuSupport::Unsupported {
                arch_family: "Unknown Vendor".to_string(),
                reason: "Unrecognized GPU vendor for Apple Metal kexts".to_string(),
            },
        ),
    }
}

fn classify_amd_gpu(device_id: u16) -> (String, MetalGpuSupport) {
    match device_id {
        // Polaris 10 / 20 / 30 (RX 470 / 480 / 570 / 580 / 590 / WX 7100)
        0x67df | 0x67ef | 0x67ff | 0x6fdf => (
            format!("AMD Radeon RX Polaris ({device_id:04x})"),
            MetalGpuSupport::NativeSupported {
                arch_family: "AMD GCN 4 Polaris".to_string(),
                max_macos: "Tahoe / Sequoia".to_string(),
                boot_arg_hint: None,
            },
        ),
        // Vega 10 / Vega 20 (Vega 56 / 64 / Radeon VII)
        0x687f | 0x6863 | 0x66af => (
            format!("AMD Radeon Vega / VII ({device_id:04x})"),
            MetalGpuSupport::NativeSupported {
                arch_family: "AMD GCN 5 Vega".to_string(),
                max_macos: "Tahoe / Sequoia".to_string(),
                boot_arg_hint: None,
            },
        ),
        // Navi 10 / 14 (RX 5500 XT / 5600 XT / 5700 / 5700 XT)
        0x731f | 0x7340 => (
            format!("AMD Radeon RX 5000 Navi 1x ({device_id:04x})"),
            MetalGpuSupport::NativeSupported {
                arch_family: "AMD RDNA 1 Navi".to_string(),
                max_macos: "Tahoe / Sequoia".to_string(),
                boot_arg_hint: Some("agdpmod=pikera".to_string()),
            },
        ),
        // Navi 21 / 23 native (RX 6600, RX 6600 XT, RX 6800, RX 6800 XT, RX 6900 XT)
        0x73bf | 0x73ff => (
            format!("AMD Radeon RX 6000 RDNA 2 ({device_id:04x})"),
            MetalGpuSupport::NativeSupported {
                arch_family: "AMD RDNA 2 Navi 21/23".to_string(),
                max_macos: "Tahoe / Sequoia".to_string(),
                boot_arg_hint: Some("agdpmod=pikera".to_string()),
            },
        ),
        // Navi 21 XTXH / RX 6950 XT / RX 6650 XT (requires spoof to 0x73bf / 0x73ff)
        0x73a5 | 0x73af => (
            format!("AMD Radeon RX 6900/6950 XT XTXH ({device_id:04x})"),
            MetalGpuSupport::SupportedWithSpoof {
                arch_family: "AMD RDNA 2 Navi 21 XTXH".to_string(),
                spoof_device_id: 0x73bf,
                note: "Spoof device-id to 0x73bf + agdpmod=pikera".to_string(),
            },
        ),
        0x73ef => (
            format!("AMD Radeon RX 6650 XT ({device_id:04x})"),
            MetalGpuSupport::SupportedWithSpoof {
                arch_family: "AMD RDNA 2 Navi 23 KXTX".to_string(),
                spoof_device_id: 0x73ff,
                note: "Spoof device-id to 0x73ff + agdpmod=pikera".to_string(),
            },
        ),
        // Navi 22 (RX 6700 XT / 6750 XT - supported via NootRX)
        0x73df => (
            format!("AMD Radeon RX 6700/6750 XT ({device_id:04x})"),
            MetalGpuSupport::SupportedWithSpoof {
                arch_family: "AMD RDNA 2 Navi 22".to_string(),
                spoof_device_id: 0x73df,
                note: "Requires NootRX.kext (no native Apple Navi 22 kext)".to_string(),
            },
        ),
        // RDNA 3 / RDNA 4 (RX 7600 / 7700 / 7800 / 7900 XT/XTX / RX 9070)
        0x744c | 0x747e | 0x7480 | 0x7550 => (
            format!("AMD Radeon RX 7000/9000 RDNA 3+ ({device_id:04x})"),
            MetalGpuSupport::Unsupported {
                arch_family: "AMD RDNA 3 / RDNA 4".to_string(),
                reason: "Apple Silicon transition ended macOS kexts at RDNA 2 (RX 6000)".to_string(),
            },
        ),
        _ => (
            format!("AMD Radeon GPU (1002:{device_id:04x})"),
            MetalGpuSupport::Unsupported {
                arch_family: "AMD Unverified SKU".to_string(),
                reason: "Verify against Apple AMD6000/AMD9500 Metal kext PCI IDs; works for Linux/Windows VFIO".to_string(),
            },
        ),
    }
}

fn classify_nvidia_gpu(device_id: u16) -> (String, MetalGpuSupport) {
    // Kepler GK104/GK107/GK110/GK208 (GTX 650-780 Ti, GT 710/730)
    if matches!(
        device_id,
        0x0fc6 | 0x1004 | 0x1005 | 0x1180 | 0x1184 | 0x1187 | 0x1287 | 0x128b
    ) {
        return (
            format!("NVIDIA GeForce Kepler ({device_id:04x})"),
            MetalGpuSupport::LegacyMacOsOnly {
                arch_family: "NVIDIA Kepler".to_string(),
                max_macos: "Monterey 12 (or OCLP patch)".to_string(),
                note: "Native Kepler Metal kexts removed in macOS Ventura+".to_string(),
            },
        );
    }

    let arch = match device_id >> 8 {
        0x13 | 0x14 | 0x17 => "NVIDIA Maxwell (GTX 900)",
        0x1b..=0x1d => "NVIDIA Pascal (GTX 1000)",
        0x1e | 0x1f | 0x21 => "NVIDIA Turing (RTX 2000 / GTX 1600)",
        0x22 | 0x24 | 0x25 => "NVIDIA Ampere (RTX 3000)",
        0x26..=0x28 => "NVIDIA Ada Lovelace (RTX 4000)",
        0x2b | 0x2c => "NVIDIA Blackwell (RTX 5000)",
        _ => "NVIDIA Modern GeForce/RTX",
    };

    (
        format!("{arch} ({device_id:04x})"),
        MetalGpuSupport::Unsupported {
            arch_family: arch.to_string(),
            reason: "Zero Apple Metal drivers exist for Maxwell/Pascal/RTX; ideal for Windows 11 & Linux CUDA VFIO only".to_string(),
        },
    )
}

fn classify_intel_gpu(device_id: u16) -> (String, MetalGpuSupport) {
    // Intel Coffee Lake / Comet Lake UHD 630 (8th-10th Gen)
    if matches!(
        device_id,
        0x3e91 | 0x3e92 | 0x3e98 | 0x3e9b | 0x9bc5 | 0x9bc8
    ) {
        return (
            format!("Intel UHD Graphics 630 ({device_id:04x})"),
            MetalGpuSupport::NativeSupported {
                arch_family: "Intel Coffee/Comet Lake iGPU".to_string(),
                max_macos: "Tahoe / Sequoia".to_string(),
                boot_arg_hint: Some("WhateverGreen IGD passthrough".to_string()),
            },
        );
    }

    (
        format!("Intel Iris Xe / Arc Graphics ({device_id:04x})"),
        MetalGpuSupport::Unsupported {
            arch_family: "Intel Gen12 Xe / Arc".to_string(),
            reason: "Apple Macs never shipped Intel 11th Gen+ Xe or Arc GPUs; no Metal driver"
                .to_string(),
        },
    )
}

pub fn probe_host_iommu() -> IommuProbe {
    let groups_dir = Path::new("/sys/kernel/iommu_groups");
    let group_count = fs::read_dir(groups_dir)
        .map(|it| it.flatten().count() as u32)
        .unwrap_or(0);
    let iommu_active = group_count > 0;
    let vfio_pci_available =
        Path::new("/sys/bus/pci/drivers/vfio-pci").exists() || Path::new("/dev/vfio/vfio").exists();

    let mut gpus = Vec::new();
    let Ok(pci_entries) = fs::read_dir("/sys/bus/pci/devices") else {
        return IommuProbe {
            iommu_active,
            vfio_pci_available,
            group_count,
            gpus,
        };
    };

    for entry in pci_entries.flatten() {
        let bdf = entry.file_name().to_string_lossy().to_string();
        let dev_path = entry.path();
        let class_code = read_hex_u32(&dev_path.join("class")).unwrap_or(0);
        // PCI Base Class 0x03 = Display Controller
        if (class_code >> 16) != 0x03 {
            continue;
        }
        let vendor_id = read_hex_u16(&dev_path.join("vendor")).unwrap_or(0);
        let device_id = read_hex_u16(&dev_path.join("device")).unwrap_or(0);
        let kernel_driver = fs::read_link(dev_path.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));

        let iommu_group = fs::read_link(dev_path.join("iommu_group"))
            .ok()
            .and_then(|p| {
                p.file_name()
                    .and_then(|n| n.to_string_lossy().parse::<u32>().ok())
            });

        let (iommu_group_isolated, companion_audio_bdf) =
            inspect_iommu_group_isolation(&bdf, iommu_group);
        let (display_name, macos_metal) = classify_macos_metal_gpu(vendor_id, device_id);

        gpus.push(PciGpuDevice {
            bdf,
            vendor_id,
            device_id,
            class_code,
            display_name,
            kernel_driver,
            iommu_group,
            iommu_group_isolated,
            companion_audio_bdf,
            macos_metal,
        });
    }
    gpus.sort_by(|a, b| a.bdf.cmp(&b.bdf));

    IommuProbe {
        iommu_active,
        vfio_pci_available,
        group_count,
        gpus,
    }
}

fn inspect_iommu_group_isolation(gpu_bdf: &str, group_id: Option<u32>) -> (bool, Option<String>) {
    let Some(gid) = group_id else {
        return (false, None);
    };
    let devs_dir = Path::new("/sys/kernel/iommu_groups")
        .join(gid.to_string())
        .join("devices");
    let Ok(entries) = fs::read_dir(devs_dir) else {
        return (false, None);
    };

    let gpu_slot_prefix = gpu_bdf.split('.').next().unwrap_or(gpu_bdf);
    let mut isolated = true;
    let mut audio_companion = None;

    for entry in entries.flatten() {
        let member_bdf = entry.file_name().to_string_lossy().to_string();
        if member_bdf == gpu_bdf {
            continue;
        }
        let class_code = read_hex_u32(
            &Path::new("/sys/bus/pci/devices")
                .join(&member_bdf)
                .join("class"),
        )
        .unwrap_or(0);
        let base_sub = class_code >> 8;
        // Allow PCIe root port/bridge (0x0604) or same-slot multifunction siblings (HDMI Audio 0x0403, USB-C 0x0c03, UCSI 0x0c80)
        if member_bdf.starts_with(gpu_slot_prefix) {
            if base_sub == 0x0403 {
                audio_companion = Some(member_bdf);
            }
        } else if base_sub != 0x0604 {
            isolated = false;
        }
    }
    (isolated, audio_companion)
}

fn read_hex_u16(path: &Path) -> Option<u16> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim().trim_start_matches("0x");
    u16::from_str_radix(trimmed, 16).ok()
}

fn read_hex_u32(path: &Path) -> Option<u32> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim().trim_start_matches("0x");
    u32::from_str_radix(trimmed, 16).ok()
}
