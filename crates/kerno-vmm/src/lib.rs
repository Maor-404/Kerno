pub mod affinity;
pub mod profile;
pub mod qemu_cmd;
pub mod qmp;
pub mod swtpm;
pub mod vfio;

pub use affinity::{get_thread_affinity, pin_thread_to_cores};
pub use profile::{
    APPLE_MACOS_LICENSING_NOTICE, AioBackend, BlockBus, MacOsGuestOptions, NetworkMode,
    UsbPassthroughRule, VfioAttachment, VirtioFsShare, VmConfig, VmState,
};
pub use qemu_cmd::{BuiltQemuCommand, build_qemu_command};
pub use qmp::{PpmFrame, QmpClient, VcpuThreadMapping, execute_qga_fstrim, parse_ppm_p6};
pub use swtpm::SwtpmInstance;

use kerno_ml::{AdvisorRecommendation, GuestOsKind, evaluate_hardware};
use kerno_probe::HardwareReport;
use kerno_storage::{
    DiskAccounting, TrimCompactReport, compact_sparse_qcow2, create_cow_clone, create_sparse_qcow2,
    inspect_disk,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmRecord {
    pub config: VmConfig,
    pub state: VmState,
    pub disk: DiskAccounting,
    pub last_qemu_cmdline: String,
    pub restart_count: u32,
}

struct RunningVmHandle {
    qemu_child: Child,
    _swtpm: Option<SwtpmInstance>,
    qmp_socket: PathBuf,
    qga_socket: PathBuf,
    user_stopped: bool,
}

/// Central zero-bloat KVM/QEMU hypervisor orchestrator managing Tri-OS profiles, sparse QCOW2 disks, QMP sockets, CPU pinning, and crash-recovery watchdog.
pub struct VmOrchestrator {
    pub pool_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub hardware: HardwareReport,
    pub recommendation: AdvisorRecommendation,
    vms: Vec<VmRecord>,
    running: BTreeMap<String, RunningVmHandle>,
}

impl VmOrchestrator {
    pub fn new(
        pool_dir: PathBuf,
        runtime_dir: PathBuf,
        hardware: HardwareReport,
    ) -> Result<Self, String> {
        fs::create_dir_all(&pool_dir).map_err(|e| format!("create pool_dir: {e}"))?;
        fs::create_dir_all(&runtime_dir).map_err(|e| format!("create runtime_dir: {e}"))?;
        let recommendation = evaluate_hardware(&hardware);

        let mut orch = Self {
            pool_dir,
            runtime_dir,
            hardware,
            recommendation,
            vms: Vec::new(),
            running: BTreeMap::new(),
        };
        orch.load_or_seed_registry()?;
        Ok(orch)
    }

    pub fn vms(&self) -> &[VmRecord] {
        &self.vms
    }

    pub fn get_vm(&self, id: &str) -> Option<&VmRecord> {
        self.vms.iter().find(|v| v.config.id == id)
    }

    pub fn total_storage_saved_bytes(&self) -> u64 {
        self.vms.iter().map(|v| v.disk.saved_bytes()).sum()
    }

    pub fn total_actual_disk_bytes(&self) -> u64 {
        self.vms.iter().map(|v| v.disk.actual_host_bytes).sum()
    }

    pub fn total_virtual_cap_bytes(&self) -> u64 {
        self.vms.iter().map(|v| v.disk.virtual_cap_bytes).sum()
    }

    fn registry_path(&self) -> PathBuf {
        self.pool_dir.join("vms.json")
    }

    fn load_or_seed_registry(&mut self) -> Result<(), String> {
        let reg_path = self.registry_path();
        if reg_path.exists()
            && let Ok(raw) = fs::read_to_string(&reg_path)
            && let Ok(configs) = serde_json::from_str::<Vec<VmConfig>>(&raw)
            && !configs.is_empty()
        {
            for cfg in configs {
                let disk = self.ensure_vm_files(&cfg)?;
                let cmd = build_qemu_command(&cfg, &self.hardware, &self.runtime_dir)
                    .map(|c| c.to_shell_preview())
                    .unwrap_or_default();
                self.vms.push(VmRecord {
                    config: cfg,
                    state: VmState::Stopped,
                    disk,
                    last_qemu_cmdline: cmd,
                    restart_count: 0,
                });
            }
            return Ok(());
        }

        // Seed 3 authentic Tri-OS sparse VMs ready out-of-the-box (< 600 KB total actual disk for > 300 GB virtual cap!)
        let use_hp =
            self.hardware.memory.hugetlbfs_mounted && self.hardware.memory.hugepages_free > 64;
        let seeds = [
            ("linux-ws", "alpine-kvm-node", GuestOsKind::Linux),
            ("win11-pro", "win11-workstation", GuestOsKind::Windows11),
            ("macos-tahoe", "macos-sequoia-dev", GuestOsKind::MacOs),
        ];
        for (id, name, os) in seeds {
            let cfg = VmConfig::from_ml_recommendation(
                id,
                name,
                os,
                &self.recommendation,
                &self.pool_dir,
                use_hp,
                false,
            );
            self.register_vm(cfg)?;
        }
        Ok(())
    }

    fn save_registry(&self) -> Result<(), String> {
        let configs: Vec<&VmConfig> = self.vms.iter().map(|v| &v.config).collect();
        let json = serde_json::to_string_pretty(&configs)
            .map_err(|e| format!("serialize vms.json: {e}"))?;
        fs::write(self.registry_path(), json).map_err(|e| format!("write vms.json: {e}"))
    }

    fn ensure_vm_files(&self, cfg: &VmConfig) -> Result<DiskAccounting, String> {
        if let Some(parent) = cfg.disk_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create vm dir: {e}"))?;
        }
        if !cfg.ovmf_vars_path.exists() {
            let _ = fs::write(&cfg.ovmf_vars_path, vec![0u8; 131_072]);
        }
        if let Some(mac) = &cfg.macos
            && !mac.opencore_qcow2.exists()
        {
            let _ = create_sparse_qcow2(&mac.opencore_qcow2, 256 * 1024 * 1024);
        }
        if cfg.disk_path.exists() {
            inspect_disk(&cfg.disk_path)
        } else {
            let cap_bytes = cfg.virtual_cap_gb.max(1) * 1024 * 1024 * 1024;
            create_sparse_qcow2(&cfg.disk_path, cap_bytes)
        }
    }

    pub fn register_vm(&mut self, cfg: VmConfig) -> Result<String, String> {
        let id = cfg.id.clone();
        let disk = self.ensure_vm_files(&cfg)?;
        let last_qemu_cmdline = build_qemu_command(&cfg, &self.hardware, &self.runtime_dir)
            .map(|b| b.to_shell_preview())
            .unwrap_or_default();

        if let Some(existing) = self.vms.iter_mut().find(|v| v.config.id == id) {
            existing.config = cfg;
            existing.disk = disk;
            existing.last_qemu_cmdline = last_qemu_cmdline;
        } else {
            self.vms.push(VmRecord {
                config: cfg,
                state: VmState::Stopped,
                disk,
                last_qemu_cmdline,
                restart_count: 0,
            });
        }
        self.save_registry()?;
        Ok(id)
    }

    /// Creates an instant Copy-on-Write thin clone of an existing VM (< 256 KB additional disk).
    pub fn clone_vm(&mut self, source_id: &str, new_name: &str) -> Result<String, String> {
        let src = self
            .get_vm(source_id)
            .ok_or_else(|| format!("VM {source_id} not found"))?
            .config
            .clone();
        let new_id = format!("{}-clone-{}", source_id, self.vms.len() + 1);
        let new_dir = self.pool_dir.join(&new_id);
        let new_disk_path = new_dir.join("root.qcow2");
        let disk = create_cow_clone(&src.disk_path, &new_disk_path)?;

        let mut cloned_cfg = src;
        cloned_cfg.id = new_id.clone();
        cloned_cfg.name = new_name.to_string();
        cloned_cfg.disk_path = new_disk_path;
        cloned_cfg.ovmf_vars_path = new_dir.join("OVMF_VARS.fd");
        let _ = fs::write(&cloned_cfg.ovmf_vars_path, vec![0u8; 131_072]);

        let last_qemu_cmdline = build_qemu_command(&cloned_cfg, &self.hardware, &self.runtime_dir)
            .map(|b| b.to_shell_preview())
            .unwrap_or_default();

        self.vms.push(VmRecord {
            config: cloned_cfg,
            state: VmState::Stopped,
            disk,
            last_qemu_cmdline,
            restart_count: 0,
        });
        self.save_registry()?;
        Ok(new_id)
    }

    /// Updates CPU core pinning for a VM (and dynamically applies `sched_setaffinity` immediately if running!).
    pub fn update_vm_pinning(
        &mut self,
        id: &str,
        cores: Vec<u32>,
        use_hugepages: bool,
    ) -> Result<(), String> {
        let idx = self
            .vms
            .iter()
            .position(|v| v.config.id == id)
            .ok_or_else(|| format!("VM {id} not found"))?;

        self.vms[idx].config.pinned_host_cores = cores.clone();
        if !cores.is_empty() {
            self.vms[idx].config.vcpus = cores.len() as u32;
        }
        self.vms[idx].config.use_hugepages = use_hugepages;
        self.vms[idx].last_qemu_cmdline =
            build_qemu_command(&self.vms[idx].config, &self.hardware, &self.runtime_dir)
                .map(|b| b.to_shell_preview())
                .unwrap_or_default();

        if let Some(handle) = self.running.get(id)
            && !cores.is_empty()
        {
            if let Ok(mut qmp) = QmpClient::connect(&handle.qmp_socket)
                && let Ok(vcpu_tids) = qmp.query_cpus_fast()
            {
                for (i, mapping) in vcpu_tids.iter().enumerate() {
                    let target_core = cores[i % cores.len()];
                    let _ = pin_thread_to_cores(mapping.host_tid, &[target_core]);
                }
            } else {
                let _ = pin_thread_to_cores(handle.qemu_child.id() as i32, &cores);
            }
        }

        self.save_registry()
    }

    pub fn start_vm(&mut self, id: &str) -> Result<String, String> {
        if self.running.contains_key(id) {
            return Ok(format!("VM {id} is already running"));
        }
        let idx = self
            .vms
            .iter()
            .position(|v| v.config.id == id)
            .ok_or_else(|| format!("VM {id} not found"))?;

        let cfg = self.vms[idx].config.clone();
        if cfg.os == GuestOsKind::MacOs {
            let _ = vfio::ensure_kvm_ignore_msrs();
        }

        let built = build_qemu_command(&cfg, &self.hardware, &self.runtime_dir)?;
        self.vms[idx].last_qemu_cmdline = built.to_shell_preview();

        if !Path::new(&built.binary).exists() {
            return Err(format!(
                "QEMU engine '{}' not installed on this host; dry-run command verified in Power Mode inspector",
                built.binary
            ));
        }
        if !self.hardware.kvm.kvm_device_present {
            return Err(
                "/dev/kvm unavailable on this host; bare-metal KVM required to launch guest"
                    .to_string(),
            );
        }

        let mut swtpm_instance = None;
        if let Some(tpm_sock) = &built.swtpm_socket {
            let swtpm_bin = self
                .hardware
                .kvm
                .swtpm_binary
                .as_deref()
                .unwrap_or("/bin/swtpm");
            let tpm_dir = self.pool_dir.join(&cfg.id).join("swtpm");
            swtpm_instance = Some(SwtpmInstance::spawn(swtpm_bin, &tpm_dir, tpm_sock)?);
        }

        let _ = fs::remove_file(&built.qmp_socket);
        let _ = fs::remove_file(&built.qga_socket);

        let child = Command::new(&built.binary)
            .args(&built.args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn QEMU: {e}"))?;

        let qemu_pid = child.id() as i32;
        if let Some(hk_core) = cfg.iothread_host_core {
            let _ = pin_thread_to_cores(qemu_pid, &[hk_core]);
        }

        for _ in 0..40 {
            if built.qmp_socket.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        // Pin individual guest vCPU threads 1:1 to dedicated host cores via QMP `query-cpus-fast` + `sched_setaffinity`
        if !cfg.pinned_host_cores.is_empty()
            && let Ok(mut qmp) = QmpClient::connect(&built.qmp_socket)
            && let Ok(vcpu_tids) = qmp.query_cpus_fast()
        {
            for (i, vcpu) in vcpu_tids.iter().enumerate() {
                let host_core = cfg.pinned_host_cores[i % cfg.pinned_host_cores.len()];
                let _ = pin_thread_to_cores(vcpu.host_tid, &[host_core]);
            }
        }

        self.running.insert(
            id.to_string(),
            RunningVmHandle {
                qemu_child: child,
                _swtpm: swtpm_instance,
                qmp_socket: built.qmp_socket,
                qga_socket: built.qga_socket,
                user_stopped: false,
            },
        );
        self.vms[idx].state = VmState::Running;
        Ok(format!("Started VM '{}' (PID {qemu_pid})", cfg.name))
    }

    pub fn pause_or_resume_vm(&mut self, id: &str) -> Result<VmState, String> {
        let idx = self
            .vms
            .iter()
            .position(|v| v.config.id == id)
            .ok_or_else(|| format!("VM {id} not found"))?;
        let handle = self
            .running
            .get(id)
            .ok_or_else(|| format!("VM {id} is not running"))?;
        let mut qmp = QmpClient::connect(&handle.qmp_socket)?;
        let next_state = if self.vms[idx].state == VmState::Paused {
            qmp.resume()?;
            VmState::Running
        } else {
            qmp.pause()?;
            VmState::Paused
        };
        self.vms[idx].state = next_state;
        Ok(next_state)
    }

    pub fn stop_vm(&mut self, id: &str, force: bool) -> Result<String, String> {
        let idx = self
            .vms
            .iter()
            .position(|v| v.config.id == id)
            .ok_or_else(|| format!("VM {id} not found"))?;

        if let Some(mut handle) = self.running.remove(id) {
            handle.user_stopped = true;
            if let Ok(mut qmp) = QmpClient::connect(&handle.qmp_socket) {
                if force {
                    let _ = qmp.quit();
                } else {
                    let _ = qmp.system_powerdown();
                    let _ = qmp.quit();
                }
            }
            let _ = handle.qemu_child.kill();
            let _ = handle.qemu_child.wait();
            let _ = fs::remove_file(&handle.qmp_socket);
            let _ = fs::remove_file(&handle.qga_socket);
        }
        self.vms[idx].state = VmState::Stopped;
        self.refresh_storage_accounting();
        Ok(format!("Stopped VM '{}'", self.vms[idx].config.name))
    }

    /// Executes online QGA `guest-fstrim` (when running) + offline/hole-punch QCOW2 compaction and updates exact Real vs. Cap bytes.
    pub fn trim_and_compact_vm(&mut self, id: &str) -> Result<TrimCompactReport, String> {
        let idx = self
            .vms
            .iter()
            .position(|v| v.config.id == id)
            .ok_or_else(|| format!("VM {id} not found"))?;

        let is_running = self.running.contains_key(id);
        let mut fstrim_ok = false;
        if let Some(handle) = self.running.get(id)
            && handle.qga_socket.exists()
            && execute_qga_fstrim(&handle.qga_socket).is_ok()
        {
            fstrim_ok = true;
        }

        let disk_path = self.vms[idx].config.disk_path.clone();
        let report = compact_sparse_qcow2(&disk_path, is_running, fstrim_ok)?;
        if let Ok(updated) = inspect_disk(&disk_path) {
            self.vms[idx].disk = updated;
        }
        Ok(report)
    }

    /// Sends raw JSON directly to a running VM's QMP socket for the Power Mode QMP Terminal.
    pub fn execute_raw_qmp(&self, id: &str, raw_json: &str) -> Result<String, String> {
        let handle = self
            .running
            .get(id)
            .ok_or_else(|| format!("VM '{id}' is stopped (start VM to attach live QMP socket)"))?;
        let mut qmp = QmpClient::connect(&handle.qmp_socket)?;
        qmp.execute_raw_json(raw_json)
    }

    pub fn capture_console_frame(&self, id: &str) -> Result<PpmFrame, String> {
        let handle = self
            .running
            .get(id)
            .ok_or_else(|| format!("VM '{id}' is not running"))?;
        let mut qmp = QmpClient::connect(&handle.qmp_socket)?;
        let scratch = self.runtime_dir.join(format!("{id}.frame.ppm"));
        qmp.screendump_ppm(&scratch)
    }

    /// Exports a portable JSON VM definition manifest alongside its sparse QCOW2 metadata for backup/migration.
    pub fn export_vm_manifest(&self, id: &str, target_file: &Path) -> Result<PathBuf, String> {
        let rec = self
            .get_vm(id)
            .ok_or_else(|| format!("VM {id} not found"))?;
        let data =
            serde_json::to_string_pretty(rec).map_err(|e| format!("serialize manifest: {e}"))?;
        fs::write(target_file, data).map_err(|e| format!("write export: {e}"))?;
        Ok(target_file.to_path_buf())
    }

    /// Periodic 1 Hz telemetry & crash-recovery watchdog tick.
    pub fn refresh_telemetry_and_watchdog(&mut self) -> Vec<String> {
        let mut events = Vec::new();
        let mut crashed_ids = Vec::new();

        for (id, handle) in &mut self.running {
            if let Ok(Some(exit_status)) = handle.qemu_child.try_wait()
                && !handle.user_stopped
            {
                crashed_ids.push((id.clone(), exit_status.to_string()));
            }
        }

        for (id, status_str) in crashed_ids {
            self.running.remove(&id);
            if let Some(vm) = self.vms.iter_mut().find(|v| v.config.id == id) {
                vm.state = VmState::Crashed;
                let should_restart = vm.config.watchdog_auto_restart && vm.restart_count < 3;
                let vm_name = vm.config.name.clone();
                if should_restart {
                    vm.restart_count += 1;
                    events.push(format!(
                        "Watchdog: VM '{vm_name}' exited ({status_str}); attempting recovery #{}",
                        vm.restart_count
                    ));
                    if let Err(e) = self.start_vm(&id) {
                        events.push(format!("Watchdog recovery skipped: {e}"));
                    }
                } else {
                    events.push(format!("VM '{vm_name}' exited ({status_str})"));
                }
            }
        }

        self.refresh_storage_accounting();
        events
    }

    pub fn refresh_storage_accounting(&mut self) {
        for vm in &mut self.vms {
            if let Ok(acct) = inspect_disk(&vm.config.disk_path) {
                vm.disk = acct;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerno_probe::fixtures;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;

    fn temp_vmm_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("kerno_vmm_test_{}_{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn tri_os_qemu_commands_enforce_v3_invariants_across_intel_and_amd() {
        let dir = temp_vmm_dir("cmd_invariants");
        let intel_hw = fixtures::intel_coffee_lake_rx6800_workstation();
        let intel_rec = evaluate_hardware(&intel_hw);

        // 1. Linux guest
        let linux_cfg = VmConfig::from_ml_recommendation(
            "lnx0",
            "void-linux",
            GuestOsKind::Linux,
            &intel_rec,
            &dir,
            true,
            true,
        );
        let linux_cmd = build_qemu_command(&linux_cfg, &intel_hw, &dir).expect("linux cmd");
        let linux_str = linux_cmd.to_shell_preview();
        assert!(linux_str.contains("q35,accel=kvm"));
        assert!(linux_str.contains("host,migratable=off,pdpe1gb=on"));
        assert!(linux_str.contains("mem-path=/dev/hugepages"));
        assert!(linux_str.contains("aio=io_uring,discard=unmap,detect-zeroes=unmap"));
        assert!(linux_str.contains("iothread=iothread0"));
        assert!(linux_str.contains("vhost=on"));
        assert!(linux_str.contains("vfio-pci,host=0000:01:00.0"));

        // 2. Windows 11 guest
        let win_cfg = VmConfig::from_ml_recommendation(
            "win0",
            "win11-ent",
            GuestOsKind::Windows11,
            &intel_rec,
            &dir,
            true,
            true,
        );
        let win_cmd = build_qemu_command(&win_cfg, &intel_hw, &dir).expect("win11 cmd");
        let win_str = win_cmd.to_shell_preview();
        assert!(win_str.contains("smm=on"));
        assert!(win_str.contains(
            "hv_relaxed,hv_vapic,hv_spinlocks=0x1fff,hv_time,hv_vpindex,hv_synic,hv_stimer"
        ));
        assert!(win_str.contains("tpm-tis,tpmdev=tpm0"));
        assert!(win_str.contains("virtio-win.iso"));

        // 3. macOS guest on AMD Zen 2+ host (verifies AMD GenuineIntel CPUID profile + OpenCore + AppleSMC)
        let amd_hw = fixtures::amd_zen2_ryzen_rx580_workstation();
        let amd_rec = evaluate_hardware(&amd_hw);
        let mac_cfg = VmConfig::from_ml_recommendation(
            "mac0",
            "macos-tahoe",
            GuestOsKind::MacOs,
            &amd_rec,
            &dir,
            true,
            false,
        );
        let mac_cmd = build_qemu_command(&mac_cfg, &amd_hw, &dir).expect("macos amd cmd");
        let mac_str = mac_cmd.to_shell_preview();
        assert!(mac_str.contains("Cascadelake-Server,vendor=GenuineIntel"));
        assert!(mac_str.contains("+avx2,+bmi1,+bmi2,+fma"));
        assert!(mac_str.contains("isa-applesmc,osk="));
        assert!(mac_str.contains("OpenCore.qcow2"));
        assert!(mac_str.contains("vfio-pci,host=0000:0a:00.0"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qmp_unix_socket_handshake_cpus_and_ppm_screendump_work_end_to_end() {
        let dir = temp_vmm_dir("qmp_mock");
        let sock_path = dir.join("test.qmp.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind mock QMP socket");

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // Send QMP greeting
            stream
                .write_all(b"{\"QMP\":{\"version\":{\"qemu\":{\"micro\":2,\"minor\":2,\"major\":9},\"package\":\"kerno-x86-64-v3\"},\"capabilities\":[\"oob\"]}}\n")
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());

            for step in 0..4 {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                let exec = req.get("execute").and_then(|v| v.as_str()).unwrap_or("");
                match (step, exec) {
                    (_, "qmp_capabilities") => {
                        stream.write_all(b"{\"return\":{}}\n").unwrap();
                    }
                    (_, "query-status") => {
                        // Emit an async event first to verify client skips events cleanly
                        stream
                            .write_all(b"{\"event\":\"RTC_CHANGE\",\"data\":{\"offset\":0}}\n")
                            .unwrap();
                        stream
                            .write_all(b"{\"return\":{\"running\":true,\"status\":\"running\"}}\n")
                            .unwrap();
                    }
                    (_, "query-cpus-fast") => {
                        let tid = std::process::id();
                        let reply =
                            format!("{{\"return\":[{{\"cpu-index\":0,\"thread-id\":{tid}}}]}}\n");
                        stream.write_all(reply.as_bytes()).unwrap();
                    }
                    (_, "screendump") => {
                        let fname = req
                            .pointer("/arguments/filename")
                            .and_then(|f| f.as_str())
                            .unwrap();
                        // Write a 2x2 P6 PPM frame
                        let mut ppm = b"P6\n2 2\n255\n".to_vec();
                        ppm.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
                        fs::write(fname, ppm).unwrap();
                        stream.write_all(b"{\"return\":{}}\n").unwrap();
                    }
                    _ => {
                        stream.write_all(b"{\"return\":{}}\n").unwrap();
                    }
                }
            }
        });

        let mut client = QmpClient::connect(&sock_path).expect("QMP connect");
        assert_eq!(client.qemu_version, "kerno-x86-64-v3");
        assert_eq!(client.query_status().unwrap(), "running");

        let cpus = client.query_cpus_fast().unwrap();
        assert_eq!(cpus.len(), 1);
        assert_eq!(cpus[0].host_tid, std::process::id() as i32);

        let frame = client.screendump_ppm(&dir.join("snap.ppm")).unwrap();
        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 2);
        assert_eq!(frame.rgb_bytes.len(), 12);

        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sched_setaffinity_roundtrip_on_current_thread() {
        let current = get_thread_affinity(0).expect("get_thread_affinity");
        assert!(!current.is_empty());
        let first_core = current[0];
        pin_thread_to_cores(0, &[first_core]).expect("pin to single core");
        let after = get_thread_affinity(0).unwrap();
        assert_eq!(after, vec![first_core]);
        // Restore original mask
        pin_thread_to_cores(0, &current).expect("restore affinity");
    }

    #[test]
    fn orchestrator_seeds_tri_os_sparse_vms_and_supports_cow_cloning() {
        let dir = temp_vmm_dir("orchestrator");
        let hw = fixtures::intel_coffee_lake_rx6800_workstation();
        let mut orch =
            VmOrchestrator::new(dir.join("pool"), dir.join("run"), hw).expect("init orchestrator");
        assert_eq!(orch.vms().len(), 3);
        assert!(orch.total_virtual_cap_bytes() >= 200 * 1024 * 1024 * 1024);
        assert!(orch.total_actual_disk_bytes() < 4 * 1024 * 1024);
        assert!(orch.total_storage_saved_bytes() > 200 * 1024 * 1024 * 1024);

        let clone_id = orch
            .clone_vm("linux-ws", "alpine-branch-1")
            .expect("cow clone vm");
        assert_eq!(orch.vms().len(), 4);
        assert!(orch.get_vm(&clone_id).unwrap().disk.backing_file.is_some());

        let _ = fs::remove_dir_all(&dir);
    }
}
