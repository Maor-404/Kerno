use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiskMediaKind {
    Nvme,
    Ssd,
    RotationalHdd,
    VirtualBlock,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockDeviceInfo {
    pub name: String,
    pub model: String,
    pub media: DiskMediaKind,
    pub size_bytes: u64,
    pub supports_discard: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageProbe {
    pub pool_path: String,
    pub pool_total_bytes: u64,
    pub pool_free_bytes: u64,
    pub io_uring_available: bool,
    pub has_nvme: bool,
    pub has_ssd: bool,
    pub devices: Vec<BlockDeviceInfo>,
}

impl StorageProbe {
    pub fn pool_free_gb(&self) -> f64 {
        self.pool_free_bytes as f64 / (1024.0 * 1024.0 * 1024.0)
    }
}

pub fn probe_host_storage(pool_dir: &Path) -> StorageProbe {
    let target_dir = if pool_dir.exists() {
        pool_dir
    } else {
        pool_dir
            .parent()
            .filter(|p| p.exists())
            .unwrap_or_else(|| Path::new("/"))
    };

    let (pool_total_bytes, pool_free_bytes) = statvfs_bytes(target_dir);
    let io_uring_available = check_io_uring_enabled();
    let devices = scan_sys_block();
    let has_nvme = devices.iter().any(|d| d.media == DiskMediaKind::Nvme);
    let has_ssd = has_nvme
        || devices
            .iter()
            .any(|d| matches!(d.media, DiskMediaKind::Ssd | DiskMediaKind::VirtualBlock));

    StorageProbe {
        pool_path: pool_dir.display().to_string(),
        pool_total_bytes,
        pool_free_bytes,
        io_uring_available,
        has_nvme,
        has_ssd,
        devices,
    }
}

fn statvfs_bytes(path: &Path) -> (u64, u64) {
    let Some(path_str) = path.to_str() else {
        return (0, 0);
    };
    let Ok(c_path) = CString::new(path_str) else {
        return (0, 0);
    };
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return (0, 0);
    }
    let frsize = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    let total = (stat.f_blocks as u64).saturating_mul(frsize);
    let avail = (stat.f_bavail as u64).saturating_mul(frsize);
    (total, avail)
}

fn check_io_uring_enabled() -> bool {
    match fs::read_to_string("/proc/sys/kernel/io_uring_disabled") {
        Ok(val) => val.trim() == "0",
        Err(_) => true,
    }
}

fn scan_sys_block() -> Vec<BlockDeviceInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/block") else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") {
            continue;
        }
        let path = entry.path();
        let sectors = fs::read_to_string(path.join("size"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        if sectors == 0 {
            continue;
        }
        let size_bytes = sectors * 512;
        let rotational = fs::read_to_string(path.join("queue/rotational"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let discard_max = fs::read_to_string(path.join("queue/discard_max_bytes"))
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let model = fs::read_to_string(path.join("device/model"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| name.clone());

        let media = if name.starts_with("nvme") {
            DiskMediaKind::Nvme
        } else if name.starts_with("vd") {
            DiskMediaKind::VirtualBlock
        } else if rotational == 0 {
            DiskMediaKind::Ssd
        } else {
            DiskMediaKind::RotationalHdd
        };

        out.push(BlockDeviceInfo {
            name,
            model,
            media,
            size_bytes,
            supports_discard: discard_max > 0,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}
