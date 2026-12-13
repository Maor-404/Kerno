use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CpuVendor {
    Intel,
    Amd,
    Unknown(String),
}

impl CpuVendor {
    pub fn short_label(&self) -> &str {
        match self {
            Self::Intel => "Intel",
            Self::Amd => "AMD",
            Self::Unknown(s) => s.as_str(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoreType {
    Standard,
    IntelPerformance,
    IntelEfficient,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreDescriptor {
    pub logical_id: u32,
    pub physical_core_id: u32,
    pub socket_id: u32,
    pub ccd_or_l3_group: u32,
    pub core_type: CoreType,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuFeatures {
    pub sse4_1: bool,
    pub sse4_2: bool,
    pub popcnt: bool,
    pub cx16: bool,
    pub movbe: bool,
    pub f16c: bool,
    pub fma: bool,
    pub avx: bool,
    pub avx2: bool,
    pub bmi1: bool,
    pub bmi2: bool,
    pub lzcnt: bool,
    pub osxsave: bool,
    pub pdpe1gb: bool,
    pub invtsc: bool,
    pub vmx: bool,
    pub svm: bool,
    pub ept: bool,
    pub npt: bool,
    pub hybrid_pe: bool,
    pub hypervisor_present: bool,
}

impl CpuFeatures {
    /// Verifies full x86-64-v3 microarchitecture level compliance (Intel Coffee Lake 8th Gen+ / Haswell+ & AMD Zen 2+ / Excavator+).
    pub fn is_x86_64_v3(&self) -> bool {
        self.sse4_1
            && self.sse4_2
            && self.popcnt
            && self.cx16
            && self.movbe
            && self.f16c
            && self.fma
            && self.avx
            && self.avx2
            && self.bmi1
            && self.bmi2
            && self.lzcnt
            && self.osxsave
    }

    pub fn missing_x86_64_v3_flags(&self) -> Vec<&'static str> {
        let checks = [
            ("SSE4.1", self.sse4_1),
            ("SSE4.2", self.sse4_2),
            ("POPCNT", self.popcnt),
            ("CX16", self.cx16),
            ("MOVBE", self.movbe),
            ("F16C", self.f16c),
            ("FMA", self.fma),
            ("AVX", self.avx),
            ("AVX2", self.avx2),
            ("BMI1", self.bmi1),
            ("BMI2", self.bmi2),
            ("LZCNT/ABM", self.lzcnt),
            ("OSXSAVE", self.osxsave),
        ];
        checks
            .into_iter()
            .filter_map(|(name, ok)| (!ok).then_some(name))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GateMode {
    /// Bare-metal PID 1 mode: strictly requires x86-64-v3 + VT-x/SVM + EPT/NPT.
    StrictBareMetal,
    /// Workstation / CI mode: strictly requires x86-64-v3; reports nested virt status if inside a VM.
    DevWorkstation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuidGateVerdict {
    pub passed: bool,
    pub x86_64_v3_ok: bool,
    pub hw_virt_ok: bool,
    pub slat_ok: bool,
    pub missing_features: Vec<String>,
    pub status_badge: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuProbe {
    pub vendor: CpuVendor,
    pub brand_string: String,
    pub family: u32,
    pub model: u32,
    pub stepping: u32,
    pub physical_cores: u32,
    pub logical_threads: u32,
    pub sockets: u32,
    pub ccd_count: u32,
    pub max_cores_per_ccd: u32,
    pub features: CpuFeatures,
    pub topology: Vec<CoreDescriptor>,
}

impl CpuProbe {
    /// Evaluates the boot-time CPUID gate against `StrictBareMetal` or `DevWorkstation` rules.
    pub fn evaluate_gate(&self, mode: GateMode, kvm_dev_present: bool) -> CpuidGateVerdict {
        let x86_64_v3_ok = self.features.is_x86_64_v3();
        let hw_virt_ok = match self.vendor {
            CpuVendor::Intel => self.features.vmx || kvm_dev_present,
            CpuVendor::Amd => self.features.svm || kvm_dev_present,
            CpuVendor::Unknown(_) => self.features.vmx || self.features.svm || kvm_dev_present,
        };
        let slat_ok = match self.vendor {
            CpuVendor::Intel => self.features.ept || kvm_dev_present,
            CpuVendor::Amd => self.features.npt || kvm_dev_present,
            CpuVendor::Unknown(_) => self.features.ept || self.features.npt || kvm_dev_present,
        };

        let mut missing_features: Vec<String> = self
            .features
            .missing_x86_64_v3_flags()
            .into_iter()
            .map(String::from)
            .collect();

        if !hw_virt_ok {
            match self.vendor {
                CpuVendor::Intel => missing_features.push("VT-x (VMX)".to_string()),
                CpuVendor::Amd => missing_features.push("AMD-V (SVM)".to_string()),
                CpuVendor::Unknown(_) => missing_features.push("VT-x/SVM".to_string()),
            }
        }
        if !slat_ok {
            match self.vendor {
                CpuVendor::Intel => missing_features.push("EPT (SLAT)".to_string()),
                CpuVendor::Amd => missing_features.push("NPT (SLAT)".to_string()),
                CpuVendor::Unknown(_) => missing_features.push("EPT/NPT (SLAT)".to_string()),
            }
        }

        let passed = match mode {
            GateMode::StrictBareMetal => x86_64_v3_ok && hw_virt_ok && slat_ok,
            GateMode::DevWorkstation => x86_64_v3_ok,
        };

        let status_badge = if x86_64_v3_ok && hw_virt_ok && slat_ok {
            format!("{} x86-64-v3 (OK)", self.vendor.short_label())
        } else if x86_64_v3_ok && self.features.hypervisor_present {
            format!("{} x86-64-v3 (Nested Guest)", self.vendor.short_label())
        } else if !x86_64_v3_ok {
            format!("{} NON-v3 (BLOCKED)", self.vendor.short_label())
        } else {
            format!("{} Virt Disabled", self.vendor.short_label())
        };

        CpuidGateVerdict {
            passed,
            x86_64_v3_ok,
            hw_virt_ok,
            slat_ok,
            missing_features,
            status_badge,
        }
    }

    /// Selects the highest-locality guest vCPU core pinning list while reserving core 0 (and E-cores if P-cores suffice) for PID 1 + QEMU iothreads.
    pub fn recommend_pinned_cores(&self, requested_vcpus: u32) -> (Vec<u32>, Vec<u32>) {
        if self.topology.is_empty() {
            return (vec![0], (0..requested_vcpus.max(1)).collect());
        }

        if self.topology.len() == 1 {
            return (vec![0], vec![0]);
        }

        // Reserve logical core 0 (and its SMT sibling if present, or an E-core on Intel Hybrid) for host PID 1 + QEMU iothread0.
        let mut host_housekeeping = Vec::new();
        let mut candidates = Vec::new();

        // Prefer efficient cores for host housekeeping on Intel Hybrid if available
        let e_cores: Vec<u32> = self
            .topology
            .iter()
            .filter(|c| c.core_type == CoreType::IntelEfficient)
            .map(|c| c.logical_id)
            .collect();

        if !e_cores.is_empty() && (self.topology.len() - e_cores.len()) >= requested_vcpus as usize
        {
            host_housekeeping.extend(e_cores.iter().copied().take(2));
            for c in &self.topology {
                if !host_housekeeping.contains(&c.logical_id) {
                    candidates.push(c.clone());
                }
            }
            // Sort P-cores first
            candidates.sort_by_key(|c| match c.core_type {
                CoreType::IntelPerformance => (0, c.ccd_or_l3_group, c.logical_id),
                CoreType::Standard => (1, c.ccd_or_l3_group, c.logical_id),
                CoreType::IntelEfficient => (2, c.ccd_or_l3_group, c.logical_id),
            });
        } else {
            let core0_phys = self.topology[0].physical_core_id;
            for c in &self.topology {
                if c.physical_core_id == core0_phys && self.topology.len() > 2 {
                    host_housekeeping.push(c.logical_id);
                } else if c.logical_id == 0 {
                    host_housekeeping.push(0);
                } else {
                    candidates.push(c.clone());
                }
            }
            if host_housekeeping.is_empty() {
                host_housekeeping.push(0);
            }
            // On AMD multi-CCD systems, prefer packing guest vCPUs onto the CCD with the most available cores first.
            let mut ccd_counts = std::collections::BTreeMap::<u32, usize>::new();
            for c in &candidates {
                *ccd_counts.entry(c.ccd_or_l3_group).or_default() += 1;
            }
            candidates.sort_by_key(|c| {
                let count = ccd_counts.get(&c.ccd_or_l3_group).copied().unwrap_or(0);
                (std::cmp::Reverse(count), c.ccd_or_l3_group, c.logical_id)
            });
        }

        let mut guest_cores: Vec<u32> = candidates
            .into_iter()
            .take(requested_vcpus.max(1) as usize)
            .map(|c| c.logical_id)
            .collect();

        // Fallback if requested_vcpus exceeds dedicated pool
        if guest_cores.len() < requested_vcpus as usize {
            for c in &self.topology {
                if !guest_cores.contains(&c.logical_id) {
                    guest_cores.push(c.logical_id);
                    if guest_cores.len() == requested_vcpus as usize {
                        break;
                    }
                }
            }
        }
        guest_cores.sort_unstable();
        host_housekeeping.sort_unstable();
        (host_housekeeping, guest_cores)
    }
}

#[cfg(target_arch = "x86_64")]
pub fn probe_host_cpu() -> CpuProbe {
    use core::arch::x86_64::{__cpuid, __cpuid_count};

    let leaf0 = __cpuid(0);
    let max_basic = leaf0.eax;
    let mut vendor_bytes = [0u8; 12];
    vendor_bytes[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
    vendor_bytes[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
    vendor_bytes[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());
    let vendor_str = String::from_utf8_lossy(&vendor_bytes).trim().to_string();
    let vendor = match vendor_str.as_str() {
        "GenuineIntel" => CpuVendor::Intel,
        "AuthenticAMD" => CpuVendor::Amd,
        _ => CpuVendor::Unknown(vendor_str),
    };

    let mut features = CpuFeatures::default();
    let mut family = 0u32;
    let mut model = 0u32;
    let mut stepping = 0u32;

    if max_basic >= 1 {
        let leaf1 = __cpuid(1);
        stepping = leaf1.eax & 0xF;
        let base_model = (leaf1.eax >> 4) & 0xF;
        let base_family = (leaf1.eax >> 8) & 0xF;
        let ext_model = (leaf1.eax >> 16) & 0xF;
        let ext_family = (leaf1.eax >> 20) & 0xFF;
        family = if base_family == 0xF {
            base_family + ext_family
        } else {
            base_family
        };
        model = if base_family == 0x6 || base_family == 0xF {
            (ext_model << 4) | base_model
        } else {
            base_model
        };

        let ecx = leaf1.ecx;
        features.vmx = (ecx & (1 << 5)) != 0;
        features.cx16 = (ecx & (1 << 13)) != 0;
        features.sse4_1 = (ecx & (1 << 19)) != 0;
        features.sse4_2 = (ecx & (1 << 20)) != 0;
        features.movbe = (ecx & (1 << 22)) != 0;
        features.popcnt = (ecx & (1 << 23)) != 0;
        features.osxsave = (ecx & (1 << 27)) != 0;
        features.avx = (ecx & (1 << 28)) != 0;
        features.f16c = (ecx & (1 << 29)) != 0;
        features.fma = (ecx & (1 << 12)) != 0;
        features.hypervisor_present = (ecx & (1 << 31)) != 0;
    }

    if max_basic >= 7 {
        let leaf7 = __cpuid_count(7, 0);
        features.bmi1 = (leaf7.ebx & (1 << 3)) != 0;
        features.avx2 = (leaf7.ebx & (1 << 5)) != 0;
        features.bmi2 = (leaf7.ebx & (1 << 8)) != 0;
        features.hybrid_pe = (leaf7.edx & (1 << 15)) != 0;
    }

    let ext0 = __cpuid(0x8000_0000);
    let max_ext = ext0.eax;
    if max_ext >= 0x8000_0001 {
        let ext1 = __cpuid(0x8000_0001);
        features.svm = (ext1.ecx & (1 << 2)) != 0;
        features.lzcnt = (ext1.ecx & (1 << 5)) != 0;
        features.pdpe1gb = (ext1.edx & (1 << 26)) != 0;
    }

    if max_ext >= 0x8000_0007 {
        let ext7 = __cpuid(0x8000_0007);
        features.invtsc = (ext7.edx & (1 << 8)) != 0;
    }

    if max_ext >= 0x8000_000A && vendor == CpuVendor::Amd {
        let svm_leaf = __cpuid(0x8000_000A);
        features.npt = (svm_leaf.edx & 1) != 0;
    }

    let mut brand_bytes = Vec::with_capacity(48);
    if max_ext >= 0x8000_0004 {
        for leaf_id in 0x8000_0002..=0x8000_0004 {
            let l = __cpuid(leaf_id);
            brand_bytes.extend_from_slice(&l.eax.to_le_bytes());
            brand_bytes.extend_from_slice(&l.ebx.to_le_bytes());
            brand_bytes.extend_from_slice(&l.ecx.to_le_bytes());
            brand_bytes.extend_from_slice(&l.edx.to_le_bytes());
        }
    }
    if let Some(nul) = brand_bytes.iter().position(|&b| b == 0) {
        brand_bytes.truncate(nul);
    }
    let mut brand_string = String::from_utf8_lossy(&brand_bytes).trim().to_string();
    if brand_string.is_empty() {
        brand_string = format!("{} Family {} Model {}", vendor.short_label(), family, model);
    }

    // Enrich EPT/NPT detection via Linux KVM kernel module sysfs parameters
    if read_sysfs_bool("/sys/module/kvm_intel/parameters/ept")
        || (vendor == CpuVendor::Intel && features.vmx)
    {
        features.ept = true;
    }
    if read_sysfs_bool("/sys/module/kvm_amd/parameters/npt")
        || (vendor == CpuVendor::Amd && features.svm)
    {
        features.npt = true;
    }

    let topology = probe_sysfs_topology(features.hybrid_pe);
    let logical_threads = topology.len().max(1) as u32;
    let mut unique_phys = std::collections::BTreeSet::new();
    let mut unique_sockets = std::collections::BTreeSet::new();
    let mut ccd_map = std::collections::BTreeMap::<u32, std::collections::BTreeSet<u32>>::new();
    for c in &topology {
        unique_phys.insert((c.socket_id, c.physical_core_id));
        unique_sockets.insert(c.socket_id);
        ccd_map
            .entry(c.ccd_or_l3_group)
            .or_default()
            .insert(c.physical_core_id);
    }
    let physical_cores = unique_phys.len().max(1) as u32;
    let sockets = unique_sockets.len().max(1) as u32;
    let ccd_count = ccd_map.len().max(1) as u32;
    let max_cores_per_ccd = ccd_map
        .values()
        .map(|s| s.len() as u32)
        .max()
        .unwrap_or(physical_cores);

    CpuProbe {
        vendor,
        brand_string,
        family,
        model,
        stepping,
        physical_cores,
        logical_threads,
        sockets,
        ccd_count,
        max_cores_per_ccd,
        features,
        topology,
    }
}

fn read_sysfs_bool(path: &str) -> bool {
    fs::read_to_string(path)
        .map(|s| matches!(s.trim(), "Y" | "y" | "1" | "true"))
        .unwrap_or(false)
}

fn probe_sysfs_topology(is_hybrid: bool) -> Vec<CoreDescriptor> {
    let sys_cpu = Path::new("/sys/devices/system/cpu");
    let mut cores = Vec::new();
    let mut capacities = Vec::new();

    for idx in 0..512u32 {
        let cpu_dir = sys_cpu.join(format!("cpu{idx}"));
        if !cpu_dir.exists() {
            if idx > 0 {
                // Check if sparse offline CPUs exist slightly further, otherwise stop cleanly
                continue;
            }
            break;
        }
        let online_path = cpu_dir.join("online");
        if online_path.exists() {
            let online = fs::read_to_string(&online_path)
                .map(|s| s.trim() == "1")
                .unwrap_or(true);
            if !online {
                continue;
            }
        }
        let phys_id = fs::read_to_string(cpu_dir.join("topology/core_id"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(idx);
        let sock_id = fs::read_to_string(cpu_dir.join("topology/physical_package_id"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let l3_shared = fs::read_to_string(cpu_dir.join("cache/index3/shared_cpu_list"))
            .ok()
            .and_then(|s| parse_first_cpu_in_list(s.trim()))
            .unwrap_or(sock_id);
        let cap = fs::read_to_string(cpu_dir.join("cpu_capacity"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(1024);

        capacities.push(cap);
        cores.push((idx, phys_id, sock_id, l3_shared, cap));
    }

    if cores.is_empty() {
        let fallback_threads = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1);
        return (0..fallback_threads)
            .map(|id| CoreDescriptor {
                logical_id: id,
                physical_core_id: id,
                socket_id: 0,
                ccd_or_l3_group: 0,
                core_type: CoreType::Standard,
            })
            .collect();
    }

    let max_cap = capacities.iter().copied().max().unwrap_or(1024);
    let min_cap = capacities.iter().copied().min().unwrap_or(1024);
    let has_cap_split = is_hybrid && max_cap > min_cap;

    // Normalize L3 group IDs to sequential 0..N CCD indices
    let mut l3_groups: Vec<u32> = cores.iter().map(|c| c.3).collect();
    l3_groups.sort_unstable();
    l3_groups.dedup();

    cores
        .into_iter()
        .map(|(logical_id, physical_core_id, socket_id, raw_l3, cap)| {
            let ccd_or_l3_group = l3_groups.iter().position(|&g| g == raw_l3).unwrap_or(0) as u32;
            let core_type = if has_cap_split {
                if cap == max_cap {
                    CoreType::IntelPerformance
                } else {
                    CoreType::IntelEfficient
                }
            } else {
                CoreType::Standard
            };
            CoreDescriptor {
                logical_id,
                physical_core_id,
                socket_id,
                ccd_or_l3_group,
                core_type,
            }
        })
        .collect()
}

fn parse_first_cpu_in_list(s: &str) -> Option<u32> {
    let first_token = s.split([',', '-']).next()?;
    first_token.trim().parse::<u32>().ok()
}
