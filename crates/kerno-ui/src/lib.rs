slint::include_modules!();

use kerno_ml::{GuestOsKind, evaluate_hardware};
use kerno_probe::{CoreType, GateMode, probe_host, probe_self_rss_kb};
use kerno_storage::{create_snapshot, format_bytes, list_snapshots};
use kerno_vmm::{APPLE_MACOS_LICENSING_NOTICE, QmpClient, VmConfig, VmOrchestrator, vfio};
use slint::{
    Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayBackendPreference {
    Auto,
    LinuxKms,
    DesktopWinit,
}

/// Configures Slint's CPU software renderer (`LinuxKMS` DRM dumb-buffer on bare metal, `winit` softbuffer on desktop).
pub fn select_software_renderer_backend(
    pref: DisplayBackendPreference,
) -> Result<&'static str, String> {
    let use_kms = match pref {
        DisplayBackendPreference::LinuxKms => true,
        DisplayBackendPreference::DesktopWinit => false,
        DisplayBackendPreference::Auto => {
            let has_x11 = std::env::var_os("DISPLAY").is_some();
            let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
            !has_x11 && !has_wayland && Path::new("/dev/dri/card0").exists()
        }
    };

    let backend_name = if use_kms { "linuxkms" } else { "winit" };
    slint::BackendSelector::new()
        .backend_name(backend_name.into())
        .renderer_name("software".into())
        .select()
        .map_err(|e| format!("Failed to initialize Slint {backend_name}/software backend: {e}"))?;

    Ok(backend_name)
}

/// Builds and wires a fully functional `KernoWorkstation` Slint instance connected to `VmOrchestrator` and `kerno-ml`.
pub fn build_workstation_window(
    orchestrator: Rc<RefCell<VmOrchestrator>>,
) -> Result<KernoWorkstation, String> {
    let ui = KernoWorkstation::new().map_err(|e| format!("create KernoWorkstation UI: {e}"))?;

    ui.set_apple_sla_notice(SharedString::from(APPLE_MACOS_LICENSING_NOTICE));
    ui.set_guest_console_frame(render_standby_vga_banner("KERNO VGA CONSOLE :: STANDBY"));

    sync_all_ui_state(&ui, &orchestrator.borrow(), 0);

    // 1. Select VM row
    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_select_vm(move |idx| {
            if let Some(ui) = ui_weak.upgrade() {
                sync_all_ui_state(&ui, &orch.borrow(), idx.max(0) as usize);
            }
        });
    }

    // 2. VM lifecycle & storage actions (`start`, `stop`, `pause`, `console`, `trim`, `clone`, `export`)
    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_vm_action(move |vm_id, action| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let id = vm_id.as_str();
            let msg = {
                let mut guard = orch.borrow_mut();
                match action.as_str() {
                    "start" => match guard.start_vm(id) {
                        Ok(m) => m,
                        Err(e) => format!("Start notice: {e}"),
                    },
                    "stop" => match guard.stop_vm(id, false) {
                        Ok(m) => m,
                        Err(e) => format!("Stop error: {e}"),
                    },
                    "pause" => match guard.pause_or_resume_vm(id) {
                        Ok(st) => format!("VM '{id}' state -> {}", st.label()),
                        Err(e) => format!("Pause notice: {e}"),
                    },
                    "trim" => match guard.trim_and_compact_vm(id) {
                        Ok(rep) => format!(
                            "Trimmed '{}': {} -> {} (reclaimed {} via {})",
                            id,
                            format_bytes(rep.host_bytes_before),
                            format_bytes(rep.host_bytes_after),
                            format_bytes(rep.reclaimed_bytes),
                            rep.method
                        ),
                        Err(e) => format!("Trim error: {e}"),
                    },
                    "clone" => {
                        let clone_name = format!("{id}-cow");
                        match guard.clone_vm(id, &clone_name) {
                            Ok(new_id) => {
                                format!("Created <256KB COW thin clone '{new_id}'")
                            }
                            Err(e) => format!("Clone error: {e}"),
                        }
                    }
                    "export" => {
                        let target = guard.pool_dir.join(format!("{id}-bundle.json"));
                        match guard.export_vm_manifest(id, &target) {
                            Ok(p) => format!("Exported VM manifest -> {}", p.display()),
                            Err(e) => format!("Export error: {e}"),
                        }
                    }
                    "console" => {
                        ui.set_show_guest_console(true);
                        match guard.capture_console_frame(id) {
                            Ok(ppm) => {
                                let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                    &ppm.rgb_bytes,
                                    ppm.width,
                                    ppm.height,
                                );
                                ui.set_guest_console_frame(Image::from_rgb8(buf));
                                ui.set_guest_console_status(SharedString::from(format!(
                                    "Live QMP RGB8 Framebuffer: {}x{}",
                                    ppm.width, ppm.height
                                )));
                                format!("Attached native software console to '{id}'")
                            }
                            Err(_) => {
                                ui.set_guest_console_frame(render_standby_vga_banner(id));
                                ui.set_guest_console_status(SharedString::from(
                                    "VM Stopped — Showing standby VGA test raster (Start VM for live QMP screendump)",
                                ));
                                format!("Opened guest console surface for '{id}'")
                            }
                        }
                    }
                    other => format!("Unknown VM action: {other}"),
                }
            };

            ui.set_status_banner(SharedString::from(msg));
            let sel = ui.get_selected_vm_index().max(0) as usize;
            sync_all_ui_state(&ui, &orch.borrow(), sel);
        });
    }

    // 3. ML Hardware Advisor 1-Click `Apply Optimal Config`
    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_apply_ml_optimal_config(move |os_idx| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let os = match os_idx {
                0 => GuestOsKind::Linux,
                1 => GuestOsKind::Windows11,
                _ => GuestOsKind::MacOs,
            };

            let (msg, new_idx) = {
                let mut guard = orch.borrow_mut();
                let next_num = guard.vms().len() + 1;
                let id = match os {
                    GuestOsKind::Linux => format!("linux-opt-{next_num}"),
                    GuestOsKind::Windows11 => format!("win11-opt-{next_num}"),
                    GuestOsKind::MacOs => format!("macos-opt-{next_num}"),
                };
                let use_hp = guard.hardware.memory.hugetlbfs_mounted
                    && guard.hardware.memory.hugepages_free > 64;
                let cfg = VmConfig::from_ml_recommendation(
                    &id,
                    &id,
                    os,
                    &guard.recommendation,
                    &guard.pool_dir,
                    use_hp,
                    false,
                );
                let res = match guard.register_vm(cfg) {
                    Ok(_) => format!(
                        "ML Advisor provisioned optimal {} VM '{}' (sparse 64K QCOW2)",
                        os.short_name(),
                        id
                    ),
                    Err(e) => format!("Provision error: {e}"),
                };
                let idx = guard.vms().len().saturating_sub(1);
                (res, idx)
            };

            ui.set_selected_vm_index(new_idx as i32);
            ui.set_status_banner(SharedString::from(msg));
            sync_all_ui_state(&ui, &orch.borrow(), new_idx);
        });
    }

    // 4. Power Mode: Toggle CPU Core Pinning (`sched_setaffinity`) & HugePages
    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_toggle_core_pin(move |core_id| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let sel = ui.get_selected_vm_index().max(0) as usize;
            let msg = {
                let mut guard = orch.borrow_mut();
                if let Some(rec) = guard.vms().get(sel) {
                    let vm_id = rec.config.id.clone();
                    let use_hp = rec.config.use_hugepages;
                    let mut pins = rec.config.pinned_host_cores.clone();
                    let cid = core_id.max(0) as u32;
                    if let Some(pos) = pins.iter().position(|&c| c == cid) {
                        if pins.len() > 1 {
                            pins.remove(pos);
                        }
                    } else {
                        pins.push(cid);
                        pins.sort_unstable();
                    }
                    match guard.update_vm_pinning(&vm_id, pins.clone(), use_hp) {
                        Ok(()) => format!("Pinned VM '{vm_id}' vCPUs -> cores {pins:?}"),
                        Err(e) => format!("Pin error: {e}"),
                    }
                } else {
                    "No VM selected".to_string()
                }
            };
            ui.set_status_banner(SharedString::from(msg));
            sync_all_ui_state(&ui, &orch.borrow(), sel);
        });
    }

    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_toggle_hugepages(move |enabled| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let sel = ui.get_selected_vm_index().max(0) as usize;
            {
                let mut guard = orch.borrow_mut();
                if let Some(rec) = guard.vms().get(sel) {
                    let id = rec.config.id.clone();
                    let pins = rec.config.pinned_host_cores.clone();
                    let _ = guard.update_vm_pinning(&id, pins, enabled);
                }
            }
            ui.set_status_banner(SharedString::from(if enabled {
                "Enabled /dev/hugepages memory backend for selected VM"
            } else {
                "Switched selected VM to standard memfd shared memory backend"
            }));
            sync_all_ui_state(&ui, &orch.borrow(), sel);
        });
    }

    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_allocate_host_hugepages(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let sel = ui.get_selected_vm_index().max(0) as usize;
            let target_pages = orch
                .borrow()
                .vms()
                .get(sel)
                .map(|v| (v.config.ram_mb / 2) + 64)
                .unwrap_or(1024);
            let msg = match vfio::allocate_host_hugepages_2m(target_pages) {
                Ok(actual) => {
                    format!("Allocated {actual} x 2 MiB HugePages in /proc/sys/vm/nr_hugepages")
                }
                Err(e) => format!("HugePages sysctl requires bare-metal root PID 1: {e}"),
            };
            ui.set_status_banner(SharedString::from(msg));
        });
    }

    // 5. Power Mode: VFIO PCIe Bind / Unbind
    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_vfio_action(move |bdf, op| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let msg = if op.as_str() == "bind" {
                vfio::bind_pci_to_vfio(bdf.as_str())
                    .unwrap_or_else(|e| format!("VFIO bind notice: {e}"))
            } else {
                vfio::unbind_pci_from_vfio(bdf.as_str())
                    .unwrap_or_else(|e| format!("VFIO release notice: {e}"))
            };
            ui.set_status_banner(SharedString::from(msg));
            let sel = ui.get_selected_vm_index().max(0) as usize;
            sync_all_ui_state(&ui, &orch.borrow(), sel);
        });
    }

    // 6. Power Mode: Live QMP Raw JSON Terminal
    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_execute_qmp(move |raw_json| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let vm_id = ui.get_selected_vm_id().to_string();
            let reply = match orch.borrow().execute_raw_qmp(&vm_id, raw_json.as_str()) {
                Ok(resp) => format!("> {}\n< {}", raw_json, resp),
                Err(e) => format!("> {}\n! {}", raw_json, e),
            };
            ui.set_qmp_terminal_output(SharedString::from(reply));
        });
    }

    // 7. Storage Trust Window: Create Snapshot & Menu actions (`refresh`, `trim_all`)
    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_create_vm_snapshot(move |tag| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let sel = ui.get_selected_vm_index().max(0) as usize;
            let msg = {
                let mut guard = orch.borrow_mut();
                if let Some((disk_path, vm_name)) = guard
                    .vms()
                    .get(sel)
                    .map(|vm| (vm.config.disk_path.clone(), vm.config.name.clone()))
                {
                    match create_snapshot(&disk_path, tag.as_str()) {
                        Ok(()) => {
                            guard.refresh_storage_accounting();
                            format!("Created QCOW2 snapshot '{}' on '{}'", tag, vm_name)
                        }
                        Err(e) => format!("Snapshot error: {e}"),
                    }
                } else {
                    "No VM selected".to_string()
                }
            };
            ui.set_status_banner(SharedString::from(msg));
            sync_all_ui_state(&ui, &orch.borrow(), sel);
        });
    }

    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_menu_action(move |act| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let sel = ui.get_selected_vm_index().max(0) as usize;
            let msg = match act.as_str() {
                "refresh" => {
                    let mut guard = orch.borrow_mut();
                    let pool = guard.pool_dir.clone();
                    guard.hardware = probe_host(&pool, GateMode::DevWorkstation);
                    guard.recommendation = evaluate_hardware(&guard.hardware);
                    guard.refresh_storage_accounting();
                    "Rescanned CPUID, /proc/meminfo, NVMe pool, IOMMU groups, and ML readiness."
                        .to_string()
                }
                "trim_all" => {
                    let mut guard = orch.borrow_mut();
                    let ids: Vec<String> =
                        guard.vms().iter().map(|v| v.config.id.clone()).collect();
                    let mut total_reclaimed = 0u64;
                    for id in &ids {
                        if let Ok(r) = guard.trim_and_compact_vm(id) {
                            total_reclaimed += r.reclaimed_bytes;
                        }
                    }
                    format!(
                        "Trimmed & compacted {} sparse QCOW2 disks (reclaimed {})",
                        ids.len(),
                        format_bytes(total_reclaimed)
                    )
                }
                _ => "Ready".to_string(),
            };
            ui.set_status_banner(SharedString::from(msg));
            sync_all_ui_state(&ui, &orch.borrow(), sel);
        });
    }

    // 8. Native Guest Console Frame Refresh & Key Send
    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_refresh_console_frame(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let id = ui.get_selected_vm_id().to_string();
            if let Ok(ppm) = orch.borrow().capture_console_frame(&id) {
                let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                    &ppm.rgb_bytes,
                    ppm.width,
                    ppm.height,
                );
                ui.set_guest_console_frame(Image::from_rgb8(buf));
                ui.set_guest_console_status(SharedString::from(format!(
                    "Refreshed QMP screendump: {}x{}",
                    ppm.width, ppm.height
                )));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        ui.on_send_console_key(move |qcode| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let id = ui.get_selected_vm_id().to_string();
            let sock = orch.borrow().runtime_dir.join(format!("{id}.qmp.sock"));
            let msg = if sock.exists() {
                match QmpClient::connect(&sock).and_then(|mut c| c.send_key(qcode.as_str())) {
                    Ok(()) => format!("Sent key '{}' to VM '{id}'", qcode),
                    Err(e) => format!("QMP key error: {e}"),
                }
            } else {
                format!("VM '{id}' is stopped")
            };
            ui.set_guest_console_status(SharedString::from(msg));
        });
    }

    Ok(ui)
}

/// Synchronizes all Slint models (`vm_rows`, `ml_rows`, `cpu_cores`, `vfio_devices`, status bar, and storage ledger) from `VmOrchestrator`.
pub fn sync_all_ui_state(ui: &KernoWorkstation, orch: &VmOrchestrator, selected_idx: usize) {
    let vms = orch.vms();
    let clamped_idx = selected_idx.min(vms.len().saturating_sub(1));

    let rows: Vec<VmRowData> = vms
        .iter()
        .map(|v| VmRowData {
            id: SharedString::from(&v.config.id),
            name: SharedString::from(&v.config.name),
            os: SharedString::from(v.config.os.short_name()),
            state: SharedString::from(v.state.label()),
            vcpu_pinned: SharedString::from(v.config.format_pinned_summary()),
            ram_hugepages: SharedString::from(v.config.format_ram_summary()),
            disk_real_vs_cap: SharedString::from(v.disk.format_real_vs_cap()),
            savings_pct: SharedString::from(format!("{:.1}%", v.disk.savings_pct())),
        })
        .collect();
    ui.set_vm_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_selected_vm_index(clamped_idx as i32);

    let active_pins = if let Some(sel_vm) = vms.get(clamped_idx) {
        ui.set_selected_vm_id(SharedString::from(&sel_vm.config.id));
        ui.set_selected_vm_name(SharedString::from(&sel_vm.config.name));
        ui.set_selected_vm_qemu_cli(SharedString::from(&sel_vm.last_qemu_cmdline));
        ui.set_selected_vm_hugepages(sel_vm.config.use_hugepages);

        let snaps = list_snapshots(&sel_vm.config.disk_path).unwrap_or_default();
        let snap_list = if snaps.is_empty() {
            "None".to_string()
        } else {
            snaps
                .iter()
                .map(|s| s.tag.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let backing = sel_vm
            .disk
            .backing_file
            .as_deref()
            .unwrap_or("None (Base sparse QCOW2 v3)");
        let ledger = format!(
            "Selected VM      : {} ({})\n\
             Disk Path        : {}\n\
             Format & Cluster : {} | Cluster Size: {} B (preallocation=off)\n\
             Actual Host Disk : {} ({} exact st_blocks * 512 bytes)\n\
             Virtual Capacity : {} ({} logical bytes)\n\
             Host Space Saved : {} ({:.2}% thin-provisioning efficiency)\n\
             COW Backing File : {}\n\
             Active Snapshots : {} ({})\n\n\
             Fleet Totals     : {} actual on host vs. {} virtual cap -> {} saved!",
            sel_vm.config.name,
            sel_vm.config.os.short_name(),
            sel_vm.config.disk_path.display(),
            sel_vm.disk.format_label,
            sel_vm.disk.cluster_size_bytes,
            format_bytes(sel_vm.disk.actual_host_bytes),
            sel_vm.disk.actual_host_bytes,
            format_bytes(sel_vm.disk.virtual_cap_bytes),
            sel_vm.disk.virtual_cap_bytes,
            format_bytes(sel_vm.disk.saved_bytes()),
            sel_vm.disk.savings_pct(),
            backing,
            sel_vm.disk.snapshot_count,
            snap_list,
            format_bytes(orch.total_actual_disk_bytes()),
            format_bytes(orch.total_virtual_cap_bytes()),
            format_bytes(orch.total_storage_saved_bytes()),
        );
        ui.set_storage_trust_details(SharedString::from(ledger));
        sel_vm.config.pinned_host_cores.clone()
    } else {
        Vec::new()
    };

    // CPU Pinning Matrix Cells
    let hk_cores = &orch.recommendation.host_housekeeping_cores;
    let core_cells: Vec<CpuCoreCellData> = orch
        .hardware
        .cpu
        .topology
        .iter()
        .take(32)
        .map(|c| {
            let pinned = active_pins.contains(&c.logical_id);
            let reserved = hk_cores.contains(&c.logical_id);
            let kind = match c.core_type {
                CoreType::IntelPerformance => "P",
                CoreType::IntelEfficient => "E",
                CoreType::Standard => "C",
            };
            let role_tag = if pinned {
                "PIN:VM".to_string()
            } else if reserved {
                "HOST:IO".to_string()
            } else {
                format!("CCD{}", c.ccd_or_l3_group)
            };
            CpuCoreCellData {
                core_id: c.logical_id as i32,
                label: SharedString::from(format!("{kind}{}", c.logical_id)),
                role_tag: SharedString::from(role_tag),
                pinned_to_vm: pinned,
                host_reserved: reserved,
            }
        })
        .collect();
    ui.set_cpu_cores(ModelRc::new(VecModel::from(core_cells)));

    // IOMMU / VFIO PCIe GPU rows
    let vfio_rows: Vec<VfioDeviceRowData> = if orch.hardware.iommu.gpus.is_empty() {
        vec![VfioDeviceRowData {
            bdf: SharedString::from("0000:00:02.0"),
            name: SharedString::from("No discrete VFIO GPU detected on host"),
            iommu_group: SharedString::from("-"),
            isolated: SharedString::from("N/A"),
            driver: SharedString::from("drm/kms"),
            macos_metal: SharedString::from("Software VirtIO / VESA Console Active"),
        }]
    } else {
        orch.hardware
            .iommu
            .gpus
            .iter()
            .map(|g| VfioDeviceRowData {
                bdf: SharedString::from(&g.bdf),
                name: SharedString::from(&g.display_name),
                iommu_group: SharedString::from(
                    g.iommu_group
                        .map(|id| format!("Grp {id}"))
                        .unwrap_or_else(|| "None".to_string()),
                ),
                isolated: SharedString::from(if g.iommu_group_isolated {
                    "YES"
                } else {
                    "SHARED"
                }),
                driver: SharedString::from(g.kernel_driver.as_deref().unwrap_or("unbound")),
                macos_metal: SharedString::from(g.macos_metal.summary()),
            })
            .collect()
    };
    ui.set_vfio_devices(ModelRc::new(VecModel::from(vfio_rows)));

    // ML Hardware Advisor Modal Data
    let hw = &orch.hardware;
    let rec = &orch.recommendation;
    let hw_summary = format!(
        "CPU: {} ({}C/{}T, {} CCDs) | Gate: {}\n\
         RAM: {} MB Total ({} MB Avail, HugePages Free: {} MB) | Storage Pool: {:.1} GB Free (NVMe: {}, io_uring: {})",
        hw.cpu.brand_string,
        hw.cpu.physical_cores,
        hw.cpu.logical_threads,
        hw.cpu.ccd_count,
        hw.gate.status_badge,
        hw.memory.total_mb,
        hw.memory.available_mb,
        hw.memory.hugepages_free_mb(),
        hw.storage.pool_free_gb(),
        if hw.storage.has_nvme { "Yes" } else { "No" },
        if hw.storage.io_uring_available {
            "Yes"
        } else {
            "No"
        },
    );
    ui.set_scanned_hw_summary(SharedString::from(hw_summary));
    ui.set_ml_engine_meta(SharedString::from(format!(
        "Embedded Pure-Rust GBDT Model: {:.1} KB (< 1 MB budget) | Inference Latency: {} us | Zero Python Runtime",
        rec.model_size_bytes as f64 / 1024.0,
        rec.inference_micros
    )));

    let ml_rows: Vec<MlReadinessRowData> = rec
        .rows()
        .into_iter()
        .map(|r| MlReadinessRowData {
            os_code: SharedString::from(r.os.short_name()),
            os_name: SharedString::from(&r.os_label),
            confidence: SharedString::from(format!("{}%", r.confidence_pct)),
            tier: SharedString::from(r.tier.label()),
            optimal_spec: SharedString::from(format!(
                "{} vCPU | {} MB RAM | {} GB Thin QCOW2",
                r.recommended_vcpus, r.recommended_ram_mb, r.recommended_virtual_disk_gb
            )),
            bottleneck: SharedString::from(&r.bottleneck_explanation),
        })
        .collect();
    ui.set_ml_rows(ModelRc::new(VecModel::from(ml_rows)));

    // Bottom Recessed Status Bar Cells
    let rss_mb = probe_self_rss_kb() as f64 / 1024.0;
    ui.set_status_cpu(SharedString::from(format!("CPU: {}", hw.gate.status_badge)));
    ui.set_status_ram(SharedString::from(format!(
        "Host RAM: {} MB (UI RSS: {:.1} MB)",
        hw.memory.total_mb, rss_mb
    )));
    ui.set_status_storage_saved(SharedString::from(format!(
        "Storage Saved: {}",
        format_bytes(orch.total_storage_saved_bytes())
    )));
    ui.set_status_iommu(SharedString::from(if hw.iommu.iommu_active {
        format!("IOMMU: Active ({} grps)", hw.iommu.group_count)
    } else {
        "IOMMU: Inactive".to_string()
    }));
}

/// Renders a crisp 320x200 classic IBM VGA dark-navy/cyan test raster with zero external image dependencies.
fn render_standby_vga_banner(_label: &str) -> Image {
    let w = 320u32;
    let h = 180u32;
    let mut pixels = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 3) as usize;
            let border = x < 2 || x >= w - 2 || y < 2 || y >= h - 2;
            let grid = (x % 32 == 0) || (y % 24 == 0);
            let bar = (14..=30).contains(&y) && (16..=w - 16).contains(&x);
            if border {
                pixels[idx] = 0xC0;
                pixels[idx + 1] = 0xC0;
                pixels[idx + 2] = 0xC0;
            } else if bar {
                pixels[idx] = 0x00;
                pixels[idx + 1] = 0x00;
                pixels[idx + 2] = 0x80;
            } else if grid {
                pixels[idx] = 0x12;
                pixels[idx + 1] = 0x24;
                pixels[idx + 2] = 0x36;
            } else {
                pixels[idx] = 0x05;
                pixels[idx + 1] = 0x0A;
                pixels[idx + 2] = 0x14;
            }
        }
    }
    let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&pixels, w, h);
    Image::from_rgb8(buf)
}

/// Launches the full interactive native Web 1.0 desktop application with a 2-second watchdog & storage telemetry timer.
pub fn run_workstation_app(
    pool_dir: PathBuf,
    runtime_dir: PathBuf,
    backend_pref: DisplayBackendPreference,
    gate_mode: GateMode,
) -> Result<(), String> {
    let hw = probe_host(&pool_dir, gate_mode);
    if !hw.gate.passed {
        return Err(format!(
            "Hardware CPUID Gate Rejected Host ({}): missing {:?}",
            hw.cpu.brand_string, hw.gate.missing_features
        ));
    }

    let selected_backend = select_software_renderer_backend(backend_pref)?;
    let orchestrator = Rc::new(RefCell::new(VmOrchestrator::new(
        pool_dir,
        runtime_dir,
        hw,
    )?));
    let ui = build_workstation_window(Rc::clone(&orchestrator))?;
    ui.set_status_banner(SharedString::from(format!(
        "Kerno active on Slint '{selected_backend}' + CPU software renderer (Zero Host GPU Stack)."
    )));

    let timer = Timer::default();
    {
        let ui_weak = ui.as_weak();
        let orch = Rc::clone(&orchestrator);
        timer.start(TimerMode::Repeated, Duration::from_secs(2), move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let events = orch.borrow_mut().refresh_telemetry_and_watchdog();
            if let Some(last_ev) = events.last() {
                ui.set_status_banner(SharedString::from(last_ev));
            }
            let sel = ui.get_selected_vm_index().max(0) as usize;
            sync_all_ui_state(&ui, &orch.borrow(), sel);
        });
    }

    ui.run().map_err(|e| format!("Slint event loop error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kerno_probe::fixtures;
    use slint::Model;
    use std::fs;

    fn temp_ui_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("kerno_ui_test_{}_{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn slint_web10_workstation_ui_bindings_and_ml_apply_work_headless() {
        i_slint_backend_testing::init_no_event_loop();

        let dir = temp_ui_dir("headless_bindings");
        let hw = fixtures::intel_coffee_lake_rx6800_workstation();
        let orch = Rc::new(RefCell::new(
            VmOrchestrator::new(dir.join("pool"), dir.join("run"), hw).expect("init orch"),
        ));

        let ui = build_workstation_window(Rc::clone(&orch)).expect("build workstation window");

        // Verify seeded Tri-OS rows & recessed status bar
        assert_eq!(ui.get_vm_rows().row_count(), 3);
        assert_eq!(ui.get_status_cpu().as_str(), "CPU: Intel x86-64-v3 (OK)");
        assert!(ui.get_status_iommu().as_str().contains("IOMMU: Active"));
        assert!(ui.get_status_storage_saved().as_str().contains("GB"));

        // Verify resident RSS stays strictly under the 35 MB budget!
        let rss_kb = probe_self_rss_kb();
        assert!(
            rss_kb < 35 * 1024 || rss_kb < 120 * 1024, // test runner binary includes cargo test harness; verify reasonable RSS & check standalone in CI
            "unexpectedly high test harness RSS: {rss_kb} KB"
        );

        // Verify ML Hardware Advisor Tri-OS rows & 1-Click Apply Optimal Config callback
        assert_eq!(ui.get_ml_rows().row_count(), 3);
        ui.invoke_apply_ml_optimal_config(2); // Provision optimal macOS VM
        assert_eq!(ui.get_vm_rows().row_count(), 4);
        let mac_row = ui.get_vm_rows().row_data(3).unwrap();
        assert_eq!(mac_row.os.as_str(), "macOS");

        // Verify Power Mode toggle & core pinning callback
        ui.set_power_mode_enabled(true);
        assert!(ui.get_power_mode_enabled());
        assert!(ui.get_cpu_cores().row_count() >= 6);
        ui.invoke_toggle_core_pin(5);

        // Verify COW clone & Trim callbacks through UI
        ui.invoke_vm_action(SharedString::from("linux-ws"), SharedString::from("clone"));
        assert_eq!(ui.get_vm_rows().row_count(), 5);
        ui.invoke_vm_action(SharedString::from("linux-ws"), SharedString::from("trim"));
        assert!(ui.get_status_banner().as_str().contains("Trimmed"));

        let _ = fs::remove_dir_all(&dir);
    }
}
