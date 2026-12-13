use kerno_probe::{GateMode, probe_host};
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountSpec {
    pub source: &'static str,
    pub target: &'static str,
    pub fstype: &'static str,
    pub flags: libc::c_ulong,
    pub options: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelCmdlineConfig {
    pub hugepages_2m: Option<u64>,
    pub vfio_pci_ids: Option<String>,
    pub pool_dir: String,
    pub ui_binary: String,
}

pub fn bare_metal_mount_table() -> Vec<MountSpec> {
    let safe_virt = (libc::MS_NOSUID | libc::MS_NOEXEC | libc::MS_NODEV) as libc::c_ulong;
    vec![
        MountSpec {
            source: "proc",
            target: "/proc",
            fstype: "proc",
            flags: safe_virt,
            options: "",
        },
        MountSpec {
            source: "sysfs",
            target: "/sys",
            fstype: "sysfs",
            flags: safe_virt,
            options: "",
        },
        MountSpec {
            source: "devtmpfs",
            target: "/dev",
            fstype: "devtmpfs",
            flags: libc::MS_NOSUID as libc::c_ulong,
            options: "mode=0755",
        },
        MountSpec {
            source: "devpts",
            target: "/dev/pts",
            fstype: "devpts",
            flags: (libc::MS_NOSUID | libc::MS_NOEXEC) as libc::c_ulong,
            options: "gid=5,mode=0620",
        },
        MountSpec {
            source: "tmpfs",
            target: "/dev/shm",
            fstype: "tmpfs",
            flags: (libc::MS_NOSUID | libc::MS_NODEV) as libc::c_ulong,
            options: "mode=1777",
        },
        MountSpec {
            source: "hugetlbfs",
            target: "/dev/hugepages",
            fstype: "hugetlbfs",
            flags: (libc::MS_NOSUID | libc::MS_NODEV) as libc::c_ulong,
            options: "pagesize=2M,mode=1770",
        },
        MountSpec {
            source: "tmpfs",
            target: "/run",
            fstype: "tmpfs",
            flags: (libc::MS_NOSUID | libc::MS_NODEV) as libc::c_ulong,
            options: "mode=0755,size=64M",
        },
        MountSpec {
            source: "tmpfs",
            target: "/tmp",
            fstype: "tmpfs",
            flags: (libc::MS_NOSUID | libc::MS_NODEV) as libc::c_ulong,
            options: "mode=1777,size=128M",
        },
    ]
}

pub fn parse_kernel_cmdline(cmdline: &str) -> KernelCmdlineConfig {
    let mut hugepages_2m = None;
    let mut vfio_pci_ids = None;
    let mut pool_dir = "/var/lib/kerno/vms".to_string();
    let mut ui_binary = "/bin/kerno".to_string();

    for token in cmdline.split_whitespace() {
        if let Some(val) = token.strip_prefix("kerno.hugepages=") {
            hugepages_2m = val.parse::<u64>().ok();
        } else if let Some(val) = token.strip_prefix("vfio-pci.ids=") {
            vfio_pci_ids = Some(val.to_string());
        } else if let Some(val) = token.strip_prefix("kerno.pool=") {
            pool_dir = val.to_string();
        } else if let Some(val) = token.strip_prefix("kerno.ui=") {
            ui_binary = val.to_string();
        }
    }

    KernelCmdlineConfig {
        hugepages_2m,
        vfio_pci_ids,
        pool_dir,
        ui_binary,
    }
}

fn mount_filesystems() -> Result<(), String> {
    for spec in bare_metal_mount_table() {
        let _ = fs::create_dir_all(spec.target);
        let c_src = CString::new(spec.source).unwrap();
        let c_tgt = CString::new(spec.target).unwrap();
        let c_fs = CString::new(spec.fstype).unwrap();
        let c_opt = CString::new(spec.options).unwrap();
        let opt_ptr = if spec.options.is_empty() {
            std::ptr::null()
        } else {
            c_opt.as_ptr() as *const libc::c_void
        };

        let rc = unsafe {
            libc::mount(
                c_src.as_ptr(),
                c_tgt.as_ptr(),
                c_fs.as_ptr(),
                spec.flags,
                opt_ptr,
            )
        };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            // EBUSY means kernel / early initramfs already mounted this point cleanly
            if err.raw_os_error() != Some(libc::EBUSY) {
                eprintln!(
                    "[kerno-init] warning: mount {} -> {} ({}) returned: {err}",
                    spec.source, spec.target, spec.fstype
                );
            }
        }
    }
    Ok(())
}

fn configure_bare_metal_kernel(kcfg: &KernelCmdlineConfig, total_ram_mb: u64) {
    let hostname = b"kerno-hypervisor";
    unsafe {
        let _ = libc::sethostname(hostname.as_ptr() as *const libc::c_char, hostname.len());
    }

    // Essential for macOS Monterey -> Sequoia/Tahoe XNU MSR reads on Intel & AMD KVM
    let _ = fs::write("/sys/module/kvm/parameters/ignore_msrs", "1\n");
    let _ = fs::write("/sys/module/kvm/parameters/report_ignored_msrs", "0\n");

    // Pre-allocate 2 MiB HugePages (defaulting to 50% of host RAM when >= 4 GiB, or explicit kerno.hugepages=N)
    let default_hp = if total_ram_mb >= 4096 {
        (total_ram_mb / 2) / 2 // 50% of RAM in 2 MiB pages
    } else {
        0
    };
    let target_hp = kcfg.hugepages_2m.unwrap_or(default_hp);
    if target_hp > 0 {
        let _ = fs::write("/proc/sys/vm/nr_hugepages", format!("{target_hp}\n"));
    }

    let _ = fs::create_dir_all(&kcfg.pool_dir);
    let _ = fs::create_dir_all("/run/kerno");
}

fn reap_zombies_nonblocking() {
    loop {
        let mut status: libc::c_int = 0;
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid <= 0 {
            break;
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_pid1 = std::process::id() == 1;

    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!(
            "kerno-init {} (Zero-Distro Bare-Metal PID 1 KVM Supervisor [x86-64-v3])",
            env!("CARGO_PKG_VERSION")
        );
        return ExitCode::SUCCESS;
    }

    if args
        .iter()
        .any(|a| a == "--dry-run" || a == "--verify-boot-plan")
    {
        let raw_cmd = fs::read_to_string("/proc/cmdline").unwrap_or_default();
        let kcfg = parse_kernel_cmdline(&raw_cmd);
        let hw = probe_host(Path::new("/"), GateMode::DevWorkstation);
        println!("=== KERNO PID 1 BARE-METAL BOOT PLAN ===");
        println!(
            "Host CPU  : {} [{}]",
            hw.cpu.brand_string, hw.gate.status_badge
        );
        println!(
            "Mounts    : {} virtual filesystems (proc, sysfs, devtmpfs, devpts, shm, hugetlbfs, run, tmp)",
            bare_metal_mount_table().len()
        );
        println!("KVM Sysfs : /sys/module/kvm/parameters/ignore_msrs = 1");
        println!(
            "UI Target : {} --backend kms --pool-dir {}",
            kcfg.ui_binary, kcfg.pool_dir
        );
        return if hw.gate.passed {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(2)
        };
    }

    if !is_pid1 {
        eprintln!(
            "kerno-init is designed to run as bare-metal PID 1 (current PID={}). Pass --dry-run to inspect the boot plan.",
            std::process::id()
        );
        return ExitCode::FAILURE;
    }

    println!("[kerno-init] Booting Kerno Bare-Metal Type-1 KVM Hypervisor (PID 1)...");
    let _ = mount_filesystems();

    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let kcfg = parse_kernel_cmdline(&cmdline);
    let hw = probe_host(Path::new(&kcfg.pool_dir), GateMode::StrictBareMetal);

    if !hw.gate.passed {
        eprintln!(
            "[kerno-init] FATAL CPUID GATE FAILURE on '{}': missing {:?}",
            hw.cpu.brand_string, hw.gate.missing_features
        );
        loop {
            thread::sleep(Duration::from_secs(60));
        }
    }

    configure_bare_metal_kernel(&kcfg, hw.memory.total_mb);
    println!(
        "[kerno-init] CPUID Gate OK ({}) | Launching Native Slint LinuxKMS Workstation: {}",
        hw.gate.status_badge, kcfg.ui_binary
    );

    // Supervise the native Slint LinuxKMS desktop application directly on DRM/KMS
    loop {
        match Command::new(&kcfg.ui_binary)
            .args([
                "--backend",
                "kms",
                "--pool-dir",
                &kcfg.pool_dir,
                "--strict-gate",
            ])
            .env("SLINT_BACKEND", "linuxkms")
            .spawn()
        {
            Ok(mut child) => loop {
                if let Ok(Some(exit_status)) = child.try_wait() {
                    eprintln!(
                        "[kerno-init] kerno UI exited with {exit_status}; respawning in 1s..."
                    );
                    break;
                }
                reap_zombies_nonblocking();
                thread::sleep(Duration::from_millis(250));
            },
            Err(e) => {
                eprintln!("[kerno-init] failed to spawn {}: {e}", kcfg.ui_binary);
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_table_includes_proc_sys_dev_and_hugetlbfs() {
        let table = bare_metal_mount_table();
        let targets: Vec<&str> = table.iter().map(|m| m.target).collect();
        assert!(targets.contains(&"/proc"));
        assert!(targets.contains(&"/sys"));
        assert!(targets.contains(&"/dev"));
        assert!(targets.contains(&"/dev/hugepages"));
        assert!(targets.contains(&"/run"));
    }

    #[test]
    fn kernel_cmdline_parser_extracts_hugepages_vfio_and_pool() {
        let cfg = parse_kernel_cmdline(
            "quiet intel_iommu=on iommu=pt vfio-pci.ids=1002:73bf,1002:ab28 kerno.hugepages=8192 kerno.pool=/mnt/nvme0/vms",
        );
        assert_eq!(cfg.hugepages_2m, Some(8192));
        assert_eq!(cfg.vfio_pci_ids.as_deref(), Some("1002:73bf,1002:ab28"));
        assert_eq!(cfg.pool_dir, "/mnt/nvme0/vms");
        assert_eq!(cfg.ui_binary, "/bin/kerno");
    }
}
