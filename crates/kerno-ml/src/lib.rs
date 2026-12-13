pub mod gbdt;

pub use gbdt::{GbdtForest, NUM_FEATURES, TreeNode, TriOsGbdtBundle};

use kerno_probe::{CpuVendor, HardwareReport, MetalGpuSupport};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use std::time::Instant;

pub const BENCHMARK_DATASET_CSV: &str = include_str!("../data/hardware_benchmarks.csv");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuestOsKind {
    Linux,
    Windows11,
    MacOs,
}

impl GuestOsKind {
    pub fn short_name(&self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::Windows11 => "Windows 10/11",
            Self::MacOs => "macOS",
        }
    }

    pub fn profile_title(&self) -> &'static str {
        match self {
            Self::Linux => "Linux (q35 + OVMF + VirtIO + vhost-net)",
            Self::Windows11 => "Windows 10/11 (Secure Boot + swtpm 2.0 + Hyper-V)",
            Self::MacOs => "macOS Monterey -> Sequoia/Tahoe (OpenCore + AppleSMC)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadinessTier {
    Optimal,
    Ready,
    Degraded,
    Blocked,
}

impl ReadinessTier {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Optimal => "OPTIMAL",
            Self::Ready => "READY",
            Self::Degraded => "LIMITED",
            Self::Blocked => "BLOCKED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsReadinessRow {
    pub os: GuestOsKind,
    pub os_label: String,
    pub confidence_pct: u8,
    pub tier: ReadinessTier,
    pub recommended_vcpus: u32,
    pub pinned_host_cores: Vec<u32>,
    pub recommended_ram_mb: u64,
    pub recommended_hugepages_2m: u64,
    pub recommended_virtual_disk_gb: u64,
    pub vfio_gpu_bdf: Option<String>,
    pub bottleneck_explanation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvisorRecommendation {
    pub model_size_bytes: usize,
    pub inference_micros: u64,
    pub host_housekeeping_cores: Vec<u32>,
    pub linux: OsReadinessRow,
    pub windows: OsReadinessRow,
    pub macos: OsReadinessRow,
    pub best_default_os: GuestOsKind,
}

impl AdvisorRecommendation {
    pub fn rows(&self) -> [&OsReadinessRow; 3] {
        [&self.linux, &self.windows, &self.macos]
    }

    pub fn row_for(&self, os: GuestOsKind) -> &OsReadinessRow {
        match os {
            GuestOsKind::Linux => &self.linux,
            GuestOsKind::Windows11 => &self.windows,
            GuestOsKind::MacOs => &self.macos,
        }
    }
}

struct EmbeddedAdvisorModel {
    bundle: TriOsGbdtBundle,
    serialized_size_bytes: usize,
}

static GLOBAL_ADVISOR: OnceLock<EmbeddedAdvisorModel> = OnceLock::new();

fn embedded_model() -> &'static EmbeddedAdvisorModel {
    GLOBAL_ADVISOR.get_or_init(|| {
        let bundle = TriOsGbdtBundle::train_from_csv(BENCHMARK_DATASET_CSV);
        let krml = bundle.to_krml_bytes();
        let serialized_size_bytes = krml.len();
        EmbeddedAdvisorModel {
            bundle,
            serialized_size_bytes,
        }
    })
}

/// Extracts the 16-dimensional normalized telemetry vector for GBDT inference.
pub fn extract_features(hw: &HardwareReport) -> [f32; NUM_FEATURES] {
    let amd_metal_score = hw
        .iommu
        .gpus
        .iter()
        .filter(|g| g.vendor_id == 0x1002)
        .map(|g| match &g.macos_metal {
            MetalGpuSupport::NativeSupported { .. } => 1.0f32,
            MetalGpuSupport::SupportedWithSpoof { .. } => 0.8f32,
            MetalGpuSupport::LegacyMacOsOnly { .. } => 0.4f32,
            MetalGpuSupport::Unsupported { .. } => 0.0f32,
        })
        .fold(0.0f32, f32::max);

    let nvidia_discrete = hw.iommu.gpus.iter().any(|g| g.vendor_id == 0x10de) as u8 as f32;

    let intel_metal_ok =
        hw.iommu
            .gpus
            .iter()
            .any(|g| g.vendor_id == 0x8086 && g.macos_metal.is_metal_ready()) as u8 as f32;

    let iommu_isolated_gpu =
        hw.iommu
            .gpus
            .iter()
            .any(|g| g.iommu_group_isolated && hw.iommu.iommu_active) as u8 as f32;

    [
        hw.gate.x86_64_v3_ok as u8 as f32,
        hw.gate.hw_virt_ok as u8 as f32,
        hw.gate.slat_ok as u8 as f32,
        hw.cpu.physical_cores as f32,
        hw.cpu.logical_threads as f32,
        hw.cpu.max_cores_per_ccd as f32,
        hw.cpu.features.hybrid_pe as u8 as f32,
        hw.memory.total_mb as f32,
        hw.memory.available_mb as f32,
        hw.cpu.features.pdpe1gb as u8 as f32,
        hw.storage.has_nvme as u8 as f32,
        hw.storage.pool_free_gb() as f32,
        iommu_isolated_gpu,
        amd_metal_score,
        nvidia_discrete,
        intel_metal_ok,
    ]
}

/// Runs pure-Rust GBDT Tri-OS inference + hardware safety invariant calibration.
pub fn evaluate_hardware(hw: &HardwareReport) -> AdvisorRecommendation {
    let model = embedded_model();
    let t0 = Instant::now();
    let feats = extract_features(hw);

    let raw_linux = model
        .bundle
        .linux_readiness
        .predict(&feats)
        .clamp(0.0, 0.99);
    let raw_win = model
        .bundle
        .windows_readiness
        .predict(&feats)
        .clamp(0.0, 0.99);
    let raw_mac = model
        .bundle
        .macos_readiness
        .predict(&feats)
        .clamp(0.0, 0.99);
    let vcpu_ratio = model
        .bundle
        .vcpu_ratio_regressor
        .predict(&feats)
        .clamp(0.25, 0.85);
    let ram_ratio = model
        .bundle
        .ram_ratio_regressor
        .predict(&feats)
        .clamp(0.30, 0.75);
    let raw_disk_gb = model
        .bundle
        .disk_gb_regressor
        .predict(&feats)
        .clamp(20.0, 512.0);
    let inference_micros = t0.elapsed().as_micros() as u64;

    // Topology-aware vCPU recommendation (capped cleanly to single CCD on AMD when advantageous)
    let raw_vcpus = ((hw.cpu.logical_threads as f32 * vcpu_ratio).round() as u32).max(1);
    let base_vcpus = if hw.cpu.logical_threads > 2 {
        raw_vcpus.min(hw.cpu.logical_threads - 1).max(2)
    } else {
        hw.cpu.logical_threads.max(1)
    };
    // Ensure power-of-two or even core counts for macOS XNU topology expectations
    let macos_vcpus = normalize_macos_vcpu_count(base_vcpus);

    let (host_housekeeping_cores, guest_pinned_cores) = hw.cpu.recommend_pinned_cores(base_vcpus);
    let (_, macos_pinned_cores) = hw.cpu.recommend_pinned_cores(macos_vcpus);

    // Reserve at least 512 MiB for PID 1 + stripped QEMU overhead, align guest RAM to 256 MiB / 2 MiB HugePage boundary
    let max_safe_guest_ram = hw.memory.total_mb.saturating_sub(768).max(512);
    let regressed_ram = ((hw.memory.total_mb as f32 * ram_ratio) as u64 / 256) * 256;
    let base_ram_mb = regressed_ram.clamp(1024.min(max_safe_guest_ram), max_safe_guest_ram);

    let free_pool_gb = (hw.storage.pool_free_gb() as u64).max(32);
    let base_disk_gb = (raw_disk_gb.round() as u64)
        .min((free_pool_gb * 8) / 10)
        .max(24);

    let isolated_passthrough_gpu = hw
        .iommu
        .gpus
        .iter()
        .find(|g| g.iommu_group_isolated && hw.iommu.iommu_active);
    let isolated_metal_gpu = hw.iommu.gpus.iter().find(|g| {
        g.iommu_group_isolated && hw.iommu.iommu_active && g.macos_metal.is_metal_ready()
    });

    let linux = build_linux_row(
        hw,
        raw_linux,
        base_vcpus,
        guest_pinned_cores.clone(),
        base_ram_mb,
        base_disk_gb,
        isolated_passthrough_gpu.map(|g| g.bdf.clone()),
    );
    let windows = build_windows_row(
        hw,
        raw_win,
        base_vcpus,
        guest_pinned_cores,
        base_ram_mb.max(4096.min(max_safe_guest_ram)),
        base_disk_gb.max(64),
        isolated_passthrough_gpu.map(|g| g.bdf.clone()),
    );
    let macos = build_macos_row(
        hw,
        raw_mac,
        macos_vcpus,
        macos_pinned_cores,
        base_ram_mb.max(4096.min(max_safe_guest_ram)),
        base_disk_gb.max(80),
        isolated_metal_gpu.map(|g| g.bdf.clone()),
    );

    let best_default_os = if linux.confidence_pct >= windows.confidence_pct
        && linux.confidence_pct >= macos.confidence_pct
    {
        GuestOsKind::Linux
    } else if windows.confidence_pct >= macos.confidence_pct {
        GuestOsKind::Windows11
    } else {
        GuestOsKind::MacOs
    };

    AdvisorRecommendation {
        model_size_bytes: model.serialized_size_bytes,
        inference_micros,
        host_housekeeping_cores,
        linux,
        windows,
        macos,
        best_default_os,
    }
}

fn normalize_macos_vcpu_count(v: u32) -> u32 {
    for &valid in &[16, 12, 8, 6, 4, 2, 1] {
        if v >= valid {
            return valid;
        }
    }
    1
}

fn tier_from_score(pct: u8, hard_blocked: bool) -> ReadinessTier {
    if hard_blocked || pct < 35 {
        ReadinessTier::Blocked
    } else if pct >= 90 {
        ReadinessTier::Optimal
    } else if pct >= 70 {
        ReadinessTier::Ready
    } else {
        ReadinessTier::Degraded
    }
}

fn build_linux_row(
    hw: &HardwareReport,
    raw_score: f32,
    vcpus: u32,
    pinned: Vec<u32>,
    ram_mb: u64,
    disk_gb: u64,
    vfio_bdf: Option<String>,
) -> OsReadinessRow {
    let mut blocked = false;
    let mut pct = (raw_score * 100.0).round() as u8;
    let mut notes = Vec::new();

    if !hw.gate.x86_64_v3_ok {
        blocked = true;
        pct = 0;
        notes.push(format!(
            "Missing x86-64-v3 ISA: {}",
            hw.gate.missing_features.join(", ")
        ));
    } else if !hw.gate.hw_virt_ok && !hw.cpu.features.hypervisor_present {
        blocked = true;
        pct = 10;
        notes.push("Enable VT-x / AMD-V in UEFI BIOS".to_string());
    } else if hw.memory.total_mb < 1536 {
        blocked = true;
        pct = 20;
        notes.push("Host RAM < 1.5 GB minimum floor".to_string());
    } else {
        notes.push(format!(
            "{} x86-64-v3 KVM + io_uring + vhost-net ready",
            hw.cpu.vendor.short_label()
        ));
        if let Some(bdf) = &vfio_bdf {
            notes.push(format!("VFIO GPU {bdf} isolated"));
        } else {
            notes.push("virtio-gpu + virtio-fs zero-copy active".to_string());
        }
    }

    OsReadinessRow {
        os: GuestOsKind::Linux,
        os_label: GuestOsKind::Linux.profile_title().to_string(),
        confidence_pct: pct,
        tier: tier_from_score(pct, blocked),
        recommended_vcpus: vcpus,
        pinned_host_cores: pinned,
        recommended_ram_mb: ram_mb,
        recommended_hugepages_2m: ram_mb / 2,
        recommended_virtual_disk_gb: disk_gb,
        vfio_gpu_bdf: vfio_bdf,
        bottleneck_explanation: notes.join(" | "),
    }
}

fn build_windows_row(
    hw: &HardwareReport,
    raw_score: f32,
    vcpus: u32,
    pinned: Vec<u32>,
    ram_mb: u64,
    disk_gb: u64,
    vfio_bdf: Option<String>,
) -> OsReadinessRow {
    let mut blocked = false;
    let mut pct = (raw_score * 100.0).round() as u8;
    let mut notes = Vec::new();

    if !hw.gate.x86_64_v3_ok {
        blocked = true;
        pct = 0;
        notes.push("Host lacks x86-64-v3 AVX2/BMI2/FMA baseline".to_string());
    } else if hw.memory.total_mb < 4096 || ram_mb < 3072 {
        blocked = hw.memory.total_mb < 3584;
        pct = pct.min(38);
        notes.push(format!(
            "RAM bottleneck: {} MB host (Windows 11 requires >= 4096 MB guest + host headroom)",
            hw.memory.total_mb
        ));
    } else {
        notes.push("Hyper-V enlightenments + OVMF Secure Boot + swtpm TPM 2.0 ready".to_string());
        if let Some(gpu) = hw.iommu.gpus.first() {
            if gpu.iommu_group_isolated && hw.iommu.iommu_active {
                notes.push(format!(
                    "DirectX 12 VFIO passthrough ready ({})",
                    gpu.display_name
                ));
            } else {
                notes.push("IOMMU GPU unisolated; using VirtIO-Win drivers".to_string());
            }
        }
    }

    OsReadinessRow {
        os: GuestOsKind::Windows11,
        os_label: GuestOsKind::Windows11.profile_title().to_string(),
        confidence_pct: pct,
        tier: tier_from_score(pct, blocked),
        recommended_vcpus: vcpus,
        pinned_host_cores: pinned,
        recommended_ram_mb: ram_mb,
        recommended_hugepages_2m: ram_mb / 2,
        recommended_virtual_disk_gb: disk_gb,
        vfio_gpu_bdf: vfio_bdf,
        bottleneck_explanation: notes.join(" | "),
    }
}

fn build_macos_row(
    hw: &HardwareReport,
    raw_score: f32,
    vcpus: u32,
    pinned: Vec<u32>,
    ram_mb: u64,
    disk_gb: u64,
    vfio_metal_bdf: Option<String>,
) -> OsReadinessRow {
    let mut blocked = false;
    let mut pct = (raw_score * 100.0).round() as u8;
    let mut notes = Vec::new();

    if !hw.cpu.features.avx2 || !hw.gate.x86_64_v3_ok {
        blocked = true;
        pct = 0;
        notes.push("macOS Ventura -> Tahoe strictly requires AVX2 (x86-64-v3)".to_string());
    } else if hw.memory.total_mb < 6144 {
        blocked = hw.memory.total_mb < 4096;
        pct = pct.min(28);
        notes.push(format!(
            "RAM floor warning: {} MB total (macOS Sequoia/Tahoe recommends >= 8192 MB)",
            hw.memory.total_mb
        ));
    } else {
        match hw.cpu.vendor {
            CpuVendor::Intel => {
                notes.push("Intel KVM native CPUID + ignore_msrs=1".to_string());
            }
            CpuVendor::Amd => {
                notes.push("AMD Zen 2+ GenuineIntel CPUID spoof + single-CCD pin".to_string());
            }
            CpuVendor::Unknown(_) => {
                notes.push("Custom x86-64 CPUID spoof profile".to_string());
            }
        }

        if let Some(metal_gpu) = hw
            .iommu
            .gpus
            .iter()
            .find(|g| g.macos_metal.is_metal_ready())
        {
            if metal_gpu.iommu_group_isolated && hw.iommu.iommu_active {
                notes.push(format!(
                    "Metal VFIO Ready: {} ({})",
                    metal_gpu.display_name,
                    metal_gpu.macos_metal.summary()
                ));
            } else {
                pct = pct.min(72);
                notes.push(format!(
                    "{} Metal-compatible, but IOMMU group not isolated",
                    metal_gpu.display_name
                ));
            }
        } else if let Some(non_metal) = hw.iommu.gpus.first() {
            pct = pct.min(59);
            notes.push(format!(
                "No Metal VFIO GPU: {} -> {} (unaccelerated VESA display only)",
                non_metal.display_name,
                non_metal.macos_metal.summary()
            ));
        } else {
            pct = pct.min(64);
            notes.push("No discrete AMD Metal GPU detected (VESA console mode only)".to_string());
        }
    }

    OsReadinessRow {
        os: GuestOsKind::MacOs,
        os_label: GuestOsKind::MacOs.profile_title().to_string(),
        confidence_pct: pct,
        tier: tier_from_score(pct, blocked),
        recommended_vcpus: vcpus,
        pinned_host_cores: pinned,
        recommended_ram_mb: ram_mb,
        recommended_hugepages_2m: ram_mb / 2,
        recommended_virtual_disk_gb: disk_gb,
        vfio_gpu_bdf: vfio_metal_bdf,
        bottleneck_explanation: notes.join(" | "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerno_probe::fixtures;

    #[test]
    fn model_footprint_well_under_1mb_and_roundtrips_krml() {
        let bundle = TriOsGbdtBundle::train_from_csv(BENCHMARK_DATASET_CSV);
        let bytes = bundle.to_krml_bytes();
        assert!(
            bytes.len() < 64 * 1024,
            "KRML model size {} exceeds 64 KB",
            bytes.len()
        );
        let decoded = TriOsGbdtBundle::from_krml_bytes(&bytes).expect("valid KRML binary");
        assert_eq!(bundle, decoded);
    }

    #[test]
    fn intel_coffee_lake_rx6800_achieves_tri_os_optimal_readiness() {
        let hw = fixtures::intel_coffee_lake_rx6800_workstation();
        let rec = evaluate_hardware(&hw);
        assert!(rec.model_size_bytes < 1_000_000);
        assert!(rec.linux.confidence_pct >= 90);
        assert!(rec.windows.confidence_pct >= 90);
        assert!(rec.macos.confidence_pct >= 90);
        assert_eq!(rec.macos.tier, ReadinessTier::Optimal);
        assert_eq!(rec.macos.vfio_gpu_bdf.as_deref(), Some("0000:01:00.0"));
    }

    #[test]
    fn intel_raptor_lake_rtx4090_flags_nvidia_metal_bottleneck_for_macos() {
        let hw = fixtures::intel_raptor_lake_rtx4090_workstation();
        let rec = evaluate_hardware(&hw);
        assert!(rec.linux.confidence_pct >= 95);
        assert!(rec.windows.confidence_pct >= 95);
        assert!(rec.macos.confidence_pct <= 60);
        assert_eq!(rec.macos.tier, ReadinessTier::Degraded);
        assert!(rec.macos.vfio_gpu_bdf.is_none());
        assert!(rec.macos.bottleneck_explanation.contains("NVIDIA"));
    }

    #[test]
    fn amd_zen2_rx580_recommends_single_ccd_and_amd_cpuid_spoof_for_macos() {
        let hw = fixtures::amd_zen2_ryzen_rx580_workstation();
        let rec = evaluate_hardware(&hw);
        assert!(rec.linux.confidence_pct >= 90);
        assert!(rec.windows.confidence_pct >= 90);
        assert!(rec.macos.confidence_pct >= 88);
        assert!(rec.macos.bottleneck_explanation.contains("AMD Zen 2+"));
        assert_eq!(rec.macos.vfio_gpu_bdf.as_deref(), Some("0000:0a:00.0"));
    }

    #[test]
    fn low_ram_minipc_penalizes_windows_and_macos_while_keeping_linux_ready() {
        let hw = fixtures::amd_zen3_low_ram_minipc();
        let rec = evaluate_hardware(&hw);
        assert!(rec.linux.confidence_pct >= 70);
        assert!(rec.windows.confidence_pct <= 40);
        assert!(rec.macos.confidence_pct <= 30);
    }

    #[test]
    fn legacy_non_v3_cpu_blocks_all_three_profiles() {
        let hw = fixtures::legacy_non_v3_sandy_bridge();
        let rec = evaluate_hardware(&hw);
        assert_eq!(rec.linux.tier, ReadinessTier::Blocked);
        assert_eq!(rec.windows.tier, ReadinessTier::Blocked);
        assert_eq!(rec.macos.tier, ReadinessTier::Blocked);
    }
}
