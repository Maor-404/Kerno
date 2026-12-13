use kerno_ml::{AdvisorRecommendation, GuestOsKind};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmState {
    Stopped,
    Running,
    Paused,
    Crashed,
}

impl VmState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Stopped => "STOPPED",
            Self::Running => "RUNNING",
            Self::Paused => "PAUSED",
            Self::Crashed => "CRASHED",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AioBackend {
    IoUring,
    Native,
}

impl AioBackend {
    pub fn qemu_arg(&self) -> &'static str {
        match self {
            Self::IoUring => "io_uring",
            Self::Native => "native",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockBus {
    VirtioBlk,
    VirtioScsi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkMode {
    VhostTap { tap_interface: String },
    UserNat { ssh_forward_port: Option<u16> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VfioAttachment {
    pub bdf: String,
    pub companion_audio_bdf: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbPassthroughRule {
    pub vendor_id: u16,
    pub product_id: u16,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtioFsShare {
    pub tag: String,
    pub vhost_user_socket: PathBuf,
}

/// Official Apple SLA / Hardware Notice required before booting macOS guests.
pub const APPLE_MACOS_LICENSING_NOTICE: &str = "macOS guests may only be virtualized on genuine Apple-branded hardware as permitted by the Apple macOS Software License Agreement, using user-supplied recovery media.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacOsGuestOptions {
    pub release_label: String,
    pub opencore_qcow2: PathBuf,
    pub recovery_media: Option<PathBuf>,
    pub applesmc_osk: String,
    pub apple_license_acknowledged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmConfig {
    pub id: String,
    pub name: String,
    pub os: GuestOsKind,
    pub vcpus: u32,
    pub pinned_host_cores: Vec<u32>,
    pub iothread_host_core: Option<u32>,
    pub ram_mb: u64,
    pub use_hugepages: bool,
    pub disk_path: PathBuf,
    pub virtual_cap_gb: u64,
    pub aio_backend: AioBackend,
    pub block_bus: BlockBus,
    pub installer_iso: Option<PathBuf>,
    pub virtio_win_iso: Option<PathBuf>,
    pub ovmf_code_path: PathBuf,
    pub ovmf_vars_path: PathBuf,
    pub secure_boot: bool,
    pub tpm2_swtpm: bool,
    pub network: NetworkMode,
    pub mac_address: String,
    pub vfio_devices: Vec<VfioAttachment>,
    pub usb_passthrough: Vec<UsbPassthroughRule>,
    pub virtio_fs: Option<VirtioFsShare>,
    pub macos: Option<MacOsGuestOptions>,
    pub watchdog_auto_restart: bool,
}

impl VmConfig {
    pub fn from_ml_recommendation(
        id: &str,
        name: &str,
        os: GuestOsKind,
        rec: &AdvisorRecommendation,
        pool_dir: &Path,
        use_hugepages: bool,
        vhost_tap: bool,
    ) -> Self {
        let row = rec.row_for(os);
        let vm_dir = pool_dir.join(id);
        let disk_path = vm_dir.join("root.qcow2");
        let ovmf_vars_path = vm_dir.join("OVMF_VARS.fd");
        let ovmf_code_path = if os == GuestOsKind::Windows11 {
            PathBuf::from("/share/ovmf/OVMF_CODE.secboot.fd")
        } else {
            PathBuf::from("/share/ovmf/OVMF_CODE.fd")
        };

        let iothread_host_core = rec.host_housekeeping_cores.first().copied();
        let network = if vhost_tap {
            NetworkMode::VhostTap {
                tap_interface: format!("ktap{}", &id[..id.len().min(4)]),
            }
        } else {
            NetworkMode::UserNat {
                ssh_forward_port: None,
            }
        };

        let vfio_devices = row
            .vfio_gpu_bdf
            .as_ref()
            .map(|bdf| {
                vec![VfioAttachment {
                    bdf: bdf.clone(),
                    companion_audio_bdf: None,
                }]
            })
            .unwrap_or_default();

        let virtio_win_iso =
            (os == GuestOsKind::Windows11).then(|| pool_dir.join("iso/virtio-win.iso"));

        let macos = (os == GuestOsKind::MacOs).then(|| MacOsGuestOptions {
            release_label: "macOS Sequoia / Tahoe".to_string(),
            opencore_qcow2: vm_dir.join("OpenCore.qcow2"),
            recovery_media: Some(vm_dir.join("BaseSystem.dmg")),
            applesmc_osk: "USER_SUPPLIED_64CHAR_APPLESMC_OSK_FROM_APPLE_HARDWARE".to_string(),
            apple_license_acknowledged: true,
        });

        let hash_byte = id.bytes().fold(0x20u8, |acc, b| acc.wrapping_add(b));
        let mac_address = format!("52:54:00:4b:10:{hash_byte:02x}");

        Self {
            id: id.to_string(),
            name: name.to_string(),
            os,
            vcpus: row.recommended_vcpus,
            pinned_host_cores: row.pinned_host_cores.clone(),
            iothread_host_core,
            ram_mb: row.recommended_ram_mb,
            use_hugepages,
            disk_path,
            virtual_cap_gb: row.recommended_virtual_disk_gb,
            aio_backend: AioBackend::IoUring,
            block_bus: match os {
                GuestOsKind::Linux => BlockBus::VirtioBlk,
                GuestOsKind::Windows11 | GuestOsKind::MacOs => BlockBus::VirtioScsi,
            },
            installer_iso: None,
            virtio_win_iso,
            ovmf_code_path,
            ovmf_vars_path,
            secure_boot: os == GuestOsKind::Windows11,
            tpm2_swtpm: os == GuestOsKind::Windows11,
            network,
            mac_address,
            vfio_devices,
            usb_passthrough: Vec::new(),
            virtio_fs: None,
            macos,
            watchdog_auto_restart: true,
        }
    }

    pub fn format_pinned_summary(&self) -> String {
        if self.pinned_host_cores.is_empty() {
            format!("{} vCPU (auto)", self.vcpus)
        } else {
            let list: Vec<String> = self
                .pinned_host_cores
                .iter()
                .map(|c| c.to_string())
                .collect();
            format!("{} [{}]", self.vcpus, list.join(","))
        }
    }

    pub fn format_ram_summary(&self) -> String {
        if self.use_hugepages {
            format!("{} MB (HP)", self.ram_mb)
        } else {
            format!("{} MB", self.ram_mb)
        }
    }
}
