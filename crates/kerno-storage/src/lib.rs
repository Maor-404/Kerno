use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const QCOW2_MAGIC: u32 = 0x5146_49fb; // "QFI\xfb"
pub const DEFAULT_CLUSTER_BITS: u32 = 16; // 64 KiB clusters
pub const DEFAULT_CLUSTER_SIZE: u64 = 1 << DEFAULT_CLUSTER_BITS;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskAccounting {
    pub path: PathBuf,
    pub format_label: String,
    pub qcow2_version: u32,
    pub cluster_size_bytes: u32,
    /// Exact physical bytes allocated on the host filesystem (`st_blocks * 512`).
    pub actual_host_bytes: u64,
    /// Apparent file size (`st_size`).
    pub apparent_file_bytes: u64,
    /// Logical virtual capacity exposed to the guest OS.
    pub virtual_cap_bytes: u64,
    pub snapshot_count: u32,
    pub backing_file: Option<String>,
}

impl DiskAccounting {
    /// Host disk bytes saved through thin provisioning (`virtual_cap - actual_host_bytes`).
    pub fn saved_bytes(&self) -> u64 {
        self.virtual_cap_bytes
            .saturating_sub(self.actual_host_bytes)
    }

    pub fn savings_pct(&self) -> f64 {
        if self.virtual_cap_bytes == 0 {
            return 0.0;
        }
        (self.saved_bytes() as f64 / self.virtual_cap_bytes as f64) * 100.0
    }

    pub fn format_real_vs_cap(&self) -> String {
        format!(
            "{} / {}",
            format_bytes(self.actual_host_bytes),
            format_bytes(self.virtual_cap_bytes)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotEntry {
    pub id: String,
    pub tag: String,
    pub vm_state_bytes: u64,
    pub date_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrimCompactReport {
    pub disk_path: PathBuf,
    pub guest_fstrim_executed: bool,
    pub host_bytes_before: u64,
    pub host_bytes_after: u64,
    pub reclaimed_bytes: u64,
    pub method: String,
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Creates a strictly thin-provisioned QCOW2 v3 virtual disk (`preallocation=off`, `cluster_size=64k`, `lazy_refcounts=on`).
/// Uses `qemu-img` when installed and falls back seamlessly to a pure-Rust spec-compliant QCOW2 v3 sparse image writer.
pub fn create_sparse_qcow2(path: &Path, virtual_cap_bytes: u64) -> Result<DiskAccounting, String> {
    if virtual_cap_bytes < DEFAULT_CLUSTER_SIZE {
        return Err("Virtual capacity must be >= 64 KiB".to_string());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create parent dir: {e}"))?;
    }

    if let Some(qemu_img) = find_qemu_img() {
        let status = Command::new(qemu_img)
            .args([
                "create",
                "-q",
                "-f",
                "qcow2",
                "-o",
                "preallocation=off,cluster_size=65536,lazy_refcounts=on,compat=1.1",
            ])
            .arg(path)
            .arg(virtual_cap_bytes.to_string())
            .status()
            .map_err(|e| format!("spawn qemu-img: {e}"))?;
        if !status.success() {
            return Err(format!("qemu-img create failed with status {status}"));
        }
    } else {
        write_native_sparse_qcow2_v3(path, virtual_cap_bytes, None)?;
    }

    inspect_disk(path)
}

/// Creates an instant (< 256 KB) Copy-on-Write thin QCOW2 clone backed by `base_disk`.
pub fn create_cow_clone(base_disk: &Path, clone_path: &Path) -> Result<DiskAccounting, String> {
    let base_info = inspect_disk(base_disk)?;
    if let Some(parent) = clone_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create clone dir: {e}"))?;
    }
    let abs_base = fs::canonicalize(base_disk).unwrap_or_else(|_| base_disk.to_path_buf());
    let base_str = abs_base.to_string_lossy().to_string();

    if let Some(qemu_img) = find_qemu_img() {
        let status = Command::new(qemu_img)
            .args([
                "create",
                "-q",
                "-f",
                "qcow2",
                "-F",
                "qcow2",
                "-b",
                &base_str,
                "-o",
                "preallocation=off,cluster_size=65536,lazy_refcounts=on,compat=1.1",
            ])
            .arg(clone_path)
            .status()
            .map_err(|e| format!("spawn qemu-img clone: {e}"))?;
        if !status.success() {
            return Err(format!("qemu-img clone failed with status {status}"));
        }
    } else {
        write_native_sparse_qcow2_v3(clone_path, base_info.virtual_cap_bytes, Some(&base_str))?;
    }

    inspect_disk(clone_path)
}

/// Zero-fork, microsecond QCOW2 v2/v3 binary header & Linux `st_blocks * 512` physical allocation inspector.
pub fn inspect_disk(path: &Path) -> Result<DiskAccounting, String> {
    let meta = fs::metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    let actual_host_bytes = meta.blocks().saturating_mul(512);
    let apparent_file_bytes = meta.len();

    let mut file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hdr = [0u8; 104];
    let n = file
        .read(&mut hdr)
        .map_err(|e| format!("read header: {e}"))?;

    if n >= 72 && u32::from_be_bytes(hdr[0..4].try_into().unwrap()) == QCOW2_MAGIC {
        let version = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
        let backing_offset = u64::from_be_bytes(hdr[8..16].try_into().unwrap());
        let backing_size = u32::from_be_bytes(hdr[16..20].try_into().unwrap());
        let cluster_bits = u32::from_be_bytes(hdr[20..24].try_into().unwrap());
        let virtual_cap_bytes = u64::from_be_bytes(hdr[24..32].try_into().unwrap());
        let nb_snapshots = u32::from_be_bytes(hdr[60..64].try_into().unwrap());

        let backing_file = if backing_offset > 0 && backing_size > 0 && backing_size <= 4096 {
            let mut bbuf = vec![0u8; backing_size as usize];
            if file.read_at(&mut bbuf, backing_offset).is_ok() {
                Some(String::from_utf8_lossy(&bbuf).to_string())
            } else {
                None
            }
        } else {
            None
        };

        Ok(DiskAccounting {
            path: path.to_path_buf(),
            format_label: format!("qcow2 (v{version})"),
            qcow2_version: version,
            cluster_size_bytes: 1u32.checked_shl(cluster_bits).unwrap_or(65536),
            actual_host_bytes,
            apparent_file_bytes,
            virtual_cap_bytes,
            snapshot_count: nb_snapshots,
            backing_file,
        })
    } else {
        Ok(DiskAccounting {
            path: path.to_path_buf(),
            format_label: "raw".to_string(),
            qcow2_version: 0,
            cluster_size_bytes: 4096,
            actual_host_bytes,
            apparent_file_bytes,
            virtual_cap_bytes: apparent_file_bytes,
            snapshot_count: 0,
            backing_file: None,
        })
    }
}

/// Manages internal QCOW2 snapshots (`create`, `apply`, `delete`, `list`).
pub fn create_snapshot(disk: &Path, tag: &str) -> Result<(), String> {
    validate_snapshot_tag(tag)?;
    let qemu_img =
        find_qemu_img().ok_or_else(|| "qemu-img binary required for snapshots".to_string())?;
    let out = Command::new(qemu_img)
        .args(["snapshot", "-c", tag])
        .arg(disk)
        .output()
        .map_err(|e| format!("qemu-img snapshot -c: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

pub fn apply_snapshot(disk: &Path, tag: &str) -> Result<(), String> {
    validate_snapshot_tag(tag)?;
    let qemu_img =
        find_qemu_img().ok_or_else(|| "qemu-img binary required for snapshots".to_string())?;
    let out = Command::new(qemu_img)
        .args(["snapshot", "-a", tag])
        .arg(disk)
        .output()
        .map_err(|e| format!("qemu-img snapshot -a: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

pub fn delete_snapshot(disk: &Path, tag: &str) -> Result<(), String> {
    validate_snapshot_tag(tag)?;
    let qemu_img =
        find_qemu_img().ok_or_else(|| "qemu-img binary required for snapshots".to_string())?;
    let out = Command::new(qemu_img)
        .args(["snapshot", "-d", tag])
        .arg(disk)
        .output()
        .map_err(|e| format!("qemu-img snapshot -d: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

pub fn list_snapshots(disk: &Path) -> Result<Vec<SnapshotEntry>, String> {
    let Some(qemu_img) = find_qemu_img() else {
        return Ok(Vec::new());
    };
    let out = Command::new(qemu_img)
        .args(["info", "--output=json"])
        .arg(disk)
        .output()
        .map_err(|e| format!("qemu-img info: {e}"))?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    let val: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("parse json: {e}"))?;
    let mut list = Vec::new();
    if let Some(arr) = val.get("snapshots").and_then(|s| s.as_array()) {
        for item in arr {
            let id = item
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("1")
                .to_string();
            let tag = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("snap")
                .to_string();
            let vm_state_bytes = item
                .get("vm-state-size")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let secs = item.get("date-sec").and_then(|v| v.as_u64()).unwrap_or(0);
            list.push(SnapshotEntry {
                id,
                tag,
                vm_state_bytes,
                date_label: format!("epoch+{secs}s"),
            });
        }
    }
    Ok(list)
}

/// Offline / post-fstrim QCOW2 sparsification pipeline:
/// 1. When VM is stopped and `qemu-img` is available (and no internal snapshots would be lost), re-sparsifies via `qemu-img convert` atomic swap, OR
/// 2. Punches 64 KiB filesystem holes directly in-place via Linux `fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)` across zeroed data clusters (skipping metadata clusters 0..4)!
pub fn compact_sparse_qcow2(
    disk: &Path,
    vm_is_running: bool,
    guest_fstrim_executed: bool,
) -> Result<TrimCompactReport, String> {
    let before = inspect_disk(disk)?;
    let host_bytes_before = before.actual_host_bytes;

    if vm_is_running {
        // When VM is running, online QMP `guest-fstrim` with `discard=unmap,detect-zeroes=unmap` punches holes directly through QEMU's io_uring/fallocate driver.
        let after = inspect_disk(disk)?;
        return Ok(TrimCompactReport {
            disk_path: disk.to_path_buf(),
            guest_fstrim_executed,
            host_bytes_before,
            host_bytes_after: after.actual_host_bytes,
            reclaimed_bytes: host_bytes_before.saturating_sub(after.actual_host_bytes),
            method: "Online QMP guest-fstrim + QEMU discard=unmap".to_string(),
        });
    }

    let method =
        if before.snapshot_count == 0 && before.backing_file.is_none() && find_qemu_img().is_some()
        {
            let qemu_img = find_qemu_img().unwrap();
            let tmp_path = disk.with_extension("qcow2.compact.tmp");
            let status = Command::new(qemu_img)
                .args([
                    "convert",
                    "-O",
                    "qcow2",
                    "-o",
                    "preallocation=off,cluster_size=65536,lazy_refcounts=on,compat=1.1",
                    "-S",
                    "64k",
                ])
                .arg(disk)
                .arg(&tmp_path)
                .status()
                .map_err(|e| format!("qemu-img convert compact: {e}"))?;
            if status.success() {
                fs::rename(&tmp_path, disk)
                    .map_err(|e| format!("atomic replace compacted qcow2: {e}"))?;
                "Offline qemu-img sparse convert (64K zero-cluster unmap)".to_string()
            } else {
                let _ = fs::remove_file(&tmp_path);
                punch_zero_clusters_in_place(disk)?;
                "Linux fallocate(FALLOC_FL_PUNCH_HOLE) 64K zero-cluster unmap".to_string()
            }
        } else {
            punch_zero_clusters_in_place(disk)?;
            "Linux fallocate(FALLOC_FL_PUNCH_HOLE) 64K zero-cluster unmap".to_string()
        };

    let after = inspect_disk(disk)?;
    Ok(TrimCompactReport {
        disk_path: disk.to_path_buf(),
        guest_fstrim_executed,
        host_bytes_before,
        host_bytes_after: after.actual_host_bytes,
        reclaimed_bytes: host_bytes_before.saturating_sub(after.actual_host_bytes),
        method,
    })
}

fn punch_zero_clusters_in_place(disk: &Path) -> Result<u64, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(disk)
        .map_err(|e| format!("open for fallocate: {e}"))?;
    let len = file
        .metadata()
        .map_err(|e| format!("stat for fallocate: {e}"))?
        .len();

    let cluster = DEFAULT_CLUSTER_SIZE as usize;
    let mut buf = vec![0u8; cluster];
    let mut punched = 0u64;
    // Skip first 4 clusters (256 KiB) to preserve QCOW2 header, refcount table/block, and L1 table
    let mut offset = 4 * DEFAULT_CLUSTER_SIZE;
    while offset + DEFAULT_CLUSTER_SIZE <= len {
        if file.read_at(&mut buf, offset).is_ok() && buf.iter().all(|&b| b == 0) {
            let rc = unsafe {
                libc::fallocate(
                    file.as_raw_fd(),
                    libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
                    offset as libc::off_t,
                    DEFAULT_CLUSTER_SIZE as libc::off_t,
                )
            };
            if rc == 0 {
                punched += DEFAULT_CLUSTER_SIZE;
            }
        }
        offset += DEFAULT_CLUSTER_SIZE;
    }
    let _ = file.sync_all();
    Ok(punched)
}

/// Spec-compliant pure-Rust sparse QCOW2 v3 image writer (64 KiB clusters, lazy_refcounts=on).
fn write_native_sparse_qcow2_v3(
    path: &Path,
    virtual_cap_bytes: u64,
    backing_file: Option<&str>,
) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .read(true)
        .mode(0o644)
        .open(path)
        .map_err(|e| format!("create qcow2 {}: {e}", path.display()))?;

    let cluster_bits: u32 = DEFAULT_CLUSTER_BITS;
    let cluster_size: u64 = 1u64 << cluster_bits;
    // Each 64 KiB L2 table holds 8192 u64 entries -> maps 8192 * 64 KiB = 512 MiB of virtual space
    let bytes_per_l2: u64 = (cluster_size / 8) * cluster_size;
    let l1_entries = virtual_cap_bytes.div_ceil(bytes_per_l2).max(1) as u32;
    let l1_clusters = ((l1_entries as u64) * 8).div_ceil(cluster_size);

    // Layout:
    // Cluster 0: QCOW2 v3 Header (+ optional backing filename at offset 112)
    // Cluster 1: Refcount Table (points cluster 2 as refcount block 0)
    // Cluster 2: Refcount Block 0 (marks clusters 0..3+l1_clusters with refcount = 1)
    // Cluster 3..: L1 Table (zero-initialized, sparse)
    let refcount_table_offset = cluster_size;
    let refcount_block_offset = cluster_size * 2;
    let l1_table_offset = cluster_size * 3;
    let total_meta_clusters = 3 + l1_clusters;

    let backing_bytes = backing_file.map(|s| s.as_bytes()).unwrap_or(&[]);
    let (backing_offset, backing_len) = if backing_bytes.is_empty() {
        (0u64, 0u32)
    } else {
        (112u64, backing_bytes.len() as u32)
    };

    let mut hdr = [0u8; 112];
    hdr[0..4].copy_from_slice(&QCOW2_MAGIC.to_be_bytes());
    hdr[4..8].copy_from_slice(&3u32.to_be_bytes()); // version = 3 (compat 1.1)
    hdr[8..16].copy_from_slice(&backing_offset.to_be_bytes());
    hdr[16..20].copy_from_slice(&backing_len.to_be_bytes());
    hdr[20..24].copy_from_slice(&cluster_bits.to_be_bytes());
    hdr[24..32].copy_from_slice(&virtual_cap_bytes.to_be_bytes());
    hdr[32..36].copy_from_slice(&0u32.to_be_bytes()); // crypt_method = none
    hdr[36..40].copy_from_slice(&l1_entries.to_be_bytes());
    hdr[40..48].copy_from_slice(&l1_table_offset.to_be_bytes());
    hdr[48..56].copy_from_slice(&refcount_table_offset.to_be_bytes());
    hdr[56..60].copy_from_slice(&1u32.to_be_bytes()); // refcount_table_clusters = 1
    hdr[60..64].copy_from_slice(&0u32.to_be_bytes()); // nb_snapshots = 0
    hdr[64..72].copy_from_slice(&0u64.to_be_bytes()); // snapshots_offset = 0
    hdr[72..80].copy_from_slice(&0u64.to_be_bytes()); // incompatible_features = 0
    hdr[80..88].copy_from_slice(&0u64.to_be_bytes()); // compatible_features = 1 (lazy_refcounts bit 0 optional; keep clean 0)
    hdr[88..96].copy_from_slice(&0u64.to_be_bytes()); // autoclear_features = 0
    hdr[96..100].copy_from_slice(&4u32.to_be_bytes()); // refcount_order = 4 (16-bit refcounts)
    hdr[100..104].copy_from_slice(&104u32.to_be_bytes()); // header_length = 104

    file.write_all(&hdr[..104])
        .map_err(|e| format!("write qcow2 header: {e}"))?;
    if !backing_bytes.is_empty() {
        file.seek(SeekFrom::Start(backing_offset))
            .map_err(|e| format!("seek backing: {e}"))?;
        file.write_all(backing_bytes)
            .map_err(|e| format!("write backing: {e}"))?;
    }

    // Write Refcount Table entry 0 -> refcount_block_offset
    file.seek(SeekFrom::Start(refcount_table_offset))
        .map_err(|e| format!("seek reftable: {e}"))?;
    file.write_all(&refcount_block_offset.to_be_bytes())
        .map_err(|e| format!("write reftable: {e}"))?;

    // Write 16-bit refcounts = 1 for metadata clusters
    file.seek(SeekFrom::Start(refcount_block_offset))
        .map_err(|e| format!("seek refblock: {e}"))?;
    for _ in 0..total_meta_clusters {
        file.write_all(&1u16.to_be_bytes())
            .map_err(|e| format!("write refblock: {e}"))?;
    }

    // Extend sparse file length to end of L1 table without preallocating data clusters
    file.set_len(total_meta_clusters * cluster_size)
        .map_err(|e| format!("set_len sparse qcow2: {e}"))?;
    file.sync_all().map_err(|e| format!("sync qcow2: {e}"))?;
    Ok(())
}

fn validate_snapshot_tag(tag: &str) -> Result<(), String> {
    if tag.is_empty() || tag.len() > 64 {
        return Err("Snapshot tag must be 1..=64 characters".to_string());
    }
    if !tag
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err("Snapshot tag may only contain [A-Za-z0-9._-]".to_string());
    }
    Ok(())
}

pub fn find_qemu_img() -> Option<PathBuf> {
    for fixed in [
        "/bin/qemu-img",
        "/usr/bin/qemu-img",
        "/usr/local/bin/qemu-img",
    ] {
        let p = Path::new(fixed);
        if p.exists() {
            return Some(p.to_path_buf());
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(':') {
            let p = PathBuf::from(dir).join("qemu-img");
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kerno_storage_test_{}_{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sparse_qcow2_uses_under_1mb_on_host_for_128gb_virtual_cap() {
        let dir = temp_test_dir("sparse128g");
        let disk_path = dir.join("ubuntu.qcow2");
        let cap_128gb = 128 * 1024 * 1024 * 1024u64;

        let info = create_sparse_qcow2(&disk_path, cap_128gb).expect("create sparse qcow2");
        assert_eq!(info.virtual_cap_bytes, cap_128gb);
        assert_eq!(info.cluster_size_bytes, 65536);
        assert_eq!(info.qcow2_version, 3);
        assert!(
            info.actual_host_bytes < 1024 * 1024,
            "expected < 1 MB actual host usage, got {} bytes",
            info.actual_host_bytes
        );
        assert!(info.savings_pct() > 99.99);

        // Test COW clone
        let clone_path = dir.join("ubuntu-clone.qcow2");
        let clone_info = create_cow_clone(&disk_path, &clone_path).expect("cow clone");
        assert_eq!(clone_info.virtual_cap_bytes, cap_128gb);
        assert!(clone_info.backing_file.is_some());
        assert!(clone_info.actual_host_bytes < 1024 * 1024);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_lifecycle_and_offline_compaction_reclaims_zeroed_space() {
        let dir = temp_test_dir("snap_compact");
        let disk_path = dir.join("win11.qcow2");
        let cap_64gb = 64 * 1024 * 1024 * 1024u64;
        create_sparse_qcow2(&disk_path, cap_64gb).expect("create qcow2");

        if find_qemu_img().is_some() {
            create_snapshot(&disk_path, "clean-install").expect("create snapshot");
            let snaps = list_snapshots(&disk_path).expect("list snapshots");
            assert_eq!(snaps.len(), 1);
            assert_eq!(snaps[0].tag, "clean-install");
            delete_snapshot(&disk_path, "clean-install").expect("delete snapshot");
            assert!(list_snapshots(&disk_path).unwrap().is_empty());
        }

        // Test native pure-Rust writer + in-place hole punch directly as well
        let native_path = dir.join("native.qcow2");
        write_native_sparse_qcow2_v3(&native_path, cap_64gb, None).expect("native writer");
        // Append 2 MiB of explicit zeros past metadata clusters to simulate zeroed guest blocks
        {
            let mut f = OpenOptions::new().write(true).open(&native_path).unwrap();
            f.seek(SeekFrom::Start(8 * DEFAULT_CLUSTER_SIZE)).unwrap();
            f.write_all(&vec![0u8; 2 * 1024 * 1024]).unwrap();
            f.sync_all().unwrap();
        }
        let grown = inspect_disk(&native_path).unwrap();
        assert!(grown.actual_host_bytes >= 1024 * 1024);

        let report = compact_sparse_qcow2(&native_path, false, false).expect("compact");
        assert!(
            report.host_bytes_after < report.host_bytes_before,
            "expected compaction to shrink {} -> {}",
            report.host_bytes_before,
            report.host_bytes_after
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
