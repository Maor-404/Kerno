pub mod cpuid;
pub mod fixtures;
pub mod iommu;
pub mod memory;
pub mod storage;

pub use cpuid::{
    CoreDescriptor, CoreType, CpuFeatures, CpuProbe, CpuVendor, CpuidGateVerdict, GateMode,
};
pub use iommu::{IommuProbe, MetalGpuSupport, PciGpuDevice, classify_macos_metal_gpu};
pub use memory::{MemoryProbe, parse_meminfo_str, probe_self_rss_kb};
pub use storage::{BlockDeviceInfo, DiskMediaKind, StorageProbe};

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvmRuntimeProbe {
    pub kvm_device_present: bool,
    pub kvm_ignore_msrs: bool,
    pub qemu_binary: Option<String>,
    pub qemu_img_binary: Option<String>,
    pub swtpm_binary: Option<String>,
    pub ovmf_code_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareReport {
    pub cpu: CpuProbe,
    pub memory: MemoryProbe,
    pub storage: StorageProbe,
    pub iommu: IommuProbe,
    pub kvm: KvmRuntimeProbe,
    pub gate: CpuidGateVerdict,
}

pub fn probe_kvm_runtime() -> KvmRuntimeProbe {
    let kvm_device_present = Path::new("/dev/kvm").exists();
    let kvm_ignore_msrs = fs::read_to_string("/sys/module/kvm/parameters/ignore_msrs")
        .map(|s| matches!(s.trim(), "Y" | "y" | "1"))
        .unwrap_or(false);

    let qemu_binary = find_executable("qemu-system-x86_64");
    let qemu_img_binary = find_executable("qemu-img");
    let swtpm_binary = find_executable("swtpm");
    let ovmf_code_path = find_ovmf_code();

    KvmRuntimeProbe {
        kvm_device_present,
        kvm_ignore_msrs,
        qemu_binary,
        qemu_img_binary,
        swtpm_binary,
        ovmf_code_path,
    }
}

pub fn probe_host(pool_dir: &Path, mode: GateMode) -> HardwareReport {
    let cpu = cpuid::probe_host_cpu();
    let memory = memory::probe_host_memory();
    let storage = storage::probe_host_storage(pool_dir);
    let iommu = iommu::probe_host_iommu();
    let kvm = probe_kvm_runtime();
    let gate = cpu.evaluate_gate(mode, kvm.kvm_device_present);

    HardwareReport {
        cpu,
        memory,
        storage,
        iommu,
        kvm,
        gate,
    }
}

fn find_executable(bin_name: &str) -> Option<String> {
    let bare_metal_candidates = [
        format!("/bin/{bin_name}"),
        format!("/sbin/{bin_name}"),
        format!("/usr/bin/{bin_name}"),
        format!("/usr/local/bin/{bin_name}"),
    ];
    for c in &bare_metal_candidates {
        if Path::new(c).exists() {
            return Some(c.clone());
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(':') {
            let candidate = PathBuf::from(dir).join(bin_name);
            if candidate.exists() {
                return Some(candidate.display().to_string());
            }
        }
    }
    None
}

fn find_ovmf_code() -> Option<String> {
    let candidates = [
        "/share/ovmf/OVMF_CODE.fd",
        "/usr/share/OVMF/OVMF_CODE_4M.fd",
        "/usr/share/OVMF/OVMF_CODE.fd",
        "/usr/share/edk2/ovmf/OVMF_CODE.fd",
        "/usr/share/qemu/OVMF.fd",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return Some(c.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intel_coffee_lake_passes_strict_v3_gate_and_metal_gpu() {
        let hw = fixtures::intel_coffee_lake_rx6800_workstation();
        assert!(hw.gate.passed);
        assert!(hw.gate.x86_64_v3_ok);
        assert!(hw.gate.hw_virt_ok);
        assert!(hw.gate.slat_ok);
        assert_eq!(hw.gate.status_badge, "Intel x86-64-v3 (OK)");
        assert!(hw.iommu.gpus[0].macos_metal.is_metal_ready());
    }

    #[test]
    fn amd_zen2_passes_strict_v3_gate_and_packs_single_ccd_pinning() {
        let hw = fixtures::amd_zen2_ryzen_rx580_workstation();
        assert!(hw.gate.passed);
        assert_eq!(hw.gate.status_badge, "AMD x86-64-v3 (OK)");
        let (host_cores, guest_cores) = hw.cpu.recommend_pinned_cores(6);
        assert!(!host_cores.is_empty());
        assert_eq!(guest_cores.len(), 6);
        // CCD 1 has all 12 logical threads untouched while CCD 0 reserved physical core 0, so all 6 guest vCPUs pack onto CCD 1!
        for &cid in &guest_cores {
            let desc = hw
                .cpu
                .topology
                .iter()
                .find(|d| d.logical_id == cid)
                .expect("core exists");
            assert_eq!(desc.ccd_or_l3_group, 1);
        }
    }

    #[test]
    fn intel_hybrid_reserves_ecores_for_host_and_pins_guest_to_pcores() {
        let hw = fixtures::intel_raptor_lake_rtx4090_workstation();
        let (host_cores, guest_cores) = hw.cpu.recommend_pinned_cores(8);
        assert!(host_cores.iter().all(|&id| id >= 16));
        assert_eq!(guest_cores.len(), 8);
        assert!(guest_cores.iter().all(|&id| id < 16));
        assert!(!hw.iommu.gpus[0].macos_metal.is_metal_ready());
    }

    #[test]
    fn pre_avx2_sandy_bridge_rejected_by_cpuid_gate() {
        let hw = fixtures::legacy_non_v3_sandy_bridge();
        assert!(!hw.gate.passed);
        assert!(!hw.gate.x86_64_v3_ok);
        assert!(hw.gate.missing_features.contains(&"AVX2".to_string()));
        assert!(hw.gate.missing_features.contains(&"BMI2".to_string()));
        assert!(hw.gate.missing_features.contains(&"FMA".to_string()));
    }

    #[test]
    fn live_host_probe_executes_without_panic() {
        let hw = probe_host(Path::new("/"), GateMode::DevWorkstation);
        assert!(hw.cpu.logical_threads >= 1);
        assert!(hw.memory.total_mb > 0);
    }
}
