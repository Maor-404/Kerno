use crate::profile::{AioBackend, BlockBus, NetworkMode, VmConfig};
use kerno_ml::GuestOsKind;
use kerno_probe::{CpuVendor, HardwareReport};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltQemuCommand {
    pub binary: String,
    pub args: Vec<String>,
    pub qmp_socket: PathBuf,
    pub qga_socket: PathBuf,
    pub swtpm_socket: Option<PathBuf>,
    pub advisories: Vec<String>,
}

impl BuiltQemuCommand {
    pub fn to_shell_preview(&self) -> String {
        let mut out = self.binary.clone();
        for a in &self.args {
            out.push(' ');
            if a.contains(' ') {
                out.push('"');
                out.push_str(a);
                out.push('"');
            } else {
                out.push_str(a);
            }
        }
        out
    }
}

/// Builds the exact stripped `qemu-system-x86_64` argument list tailored for universal Intel Coffee Lake+ & AMD Zen 2+ (`x86-64-v3`) bare-metal execution.
pub fn build_qemu_command(
    cfg: &VmConfig,
    hw: &HardwareReport,
    runtime_dir: &Path,
) -> Result<BuiltQemuCommand, String> {
    if !hw.gate.x86_64_v3_ok {
        return Err(format!(
            "CPUID gate failed: host CPU lacks required x86-64-v3 flags ({})",
            hw.gate.missing_features.join(", ")
        ));
    }

    let binary = hw
        .kvm
        .qemu_binary
        .clone()
        .unwrap_or_else(|| "/bin/qemu-system-x86_64".to_string());

    let qmp_socket = runtime_dir.join(format!("{}.qmp.sock", cfg.id));
    let qga_socket = runtime_dir.join(format!("{}.qga.sock", cfg.id));
    let swtpm_socket = cfg
        .tpm2_swtpm
        .then(|| runtime_dir.join(format!("{}.swtpm.sock", cfg.id)));

    let mut args = Vec::with_capacity(64);
    let mut advisories = Vec::new();

    args.extend([
        "-name".to_string(),
        format!("{},process=kerno-{}", cfg.name, cfg.id),
    ]);
    args.push("-nodefaults".to_string());
    args.push("-no-user-config".to_string());

    // 1. Machine chipset: q35 + KVM + in-kernel irqchip (+ SMM for Windows 11 Secure Boot)
    let smm_flag = if cfg.secure_boot { ",smm=on" } else { "" };
    args.extend([
        "-machine".to_string(),
        format!("q35,accel=kvm,kernel-irqchip=on,vmport=off,hpet=off{smm_flag}"),
    ]);

    // 2. Tri-OS CPU flags (Intel Coffee Lake+ & AMD Zen 2+ universal handling)
    let cpu_arg = build_cpu_arg(cfg, hw, &mut advisories)?;
    args.extend(["-cpu".to_string(), cpu_arg]);

    args.extend([
        "-smp".to_string(),
        format!(
            "{v},sockets=1,dies=1,cores={v},threads=1",
            v = cfg.vcpus.max(1)
        ),
    ]);

    // 3. Memory & HugePages (`/dev/hugepages` zero-page-fault TLB optimization)
    args.extend(["-m".to_string(), format!("{}M", cfg.ram_mb)]);
    if cfg.use_hugepages {
        args.extend([
            "-object".to_string(),
            format!(
                "memory-backend-file,id=mem0,size={}M,mem-path=/dev/hugepages,share=on,prealloc=on",
                cfg.ram_mb
            ),
            "-numa".to_string(),
            "node,memdev=mem0".to_string(),
        ]);
    } else {
        args.extend([
            "-object".to_string(),
            format!("memory-backend-memfd,id=mem0,size={}M,share=on", cfg.ram_mb),
            "-numa".to_string(),
            "node,memdev=mem0".to_string(),
        ]);
    }

    // 4. OVMF UEFI pflash firmware
    args.extend([
        "-drive".to_string(),
        format!(
            "if=pflash,format=raw,readonly=on,file={}",
            cfg.ovmf_code_path.display()
        ),
        "-drive".to_string(),
        format!("if=pflash,format=raw,file={}", cfg.ovmf_vars_path.display()),
    ]);

    if cfg.secure_boot {
        args.extend([
            "-global".to_string(),
            "driver=cfi.pflash01,property=secure,value=on".to_string(),
        ]);
    }

    // 5. Dedicated IOThread + Zero-Wasted-Storage sparse QCOW2 (`cache=none`, `aio=io_uring`/`native`, `discard=unmap`, `detect-zeroes=unmap`)
    args.extend(["-object".to_string(), "iothread,id=iothread0".to_string()]);

    let effective_aio = if cfg.aio_backend == AioBackend::IoUring && !hw.storage.io_uring_available
    {
        advisories.push("Kernel io_uring disabled; falling back cleanly to aio=native".to_string());
        AioBackend::Native
    } else {
        cfg.aio_backend
    };

    args.extend([
        "-drive".to_string(),
        format!(
            "file={},if=none,id=drive0,format=qcow2,cache=none,aio={},discard=unmap,detect-zeroes=unmap",
            cfg.disk_path.display(),
            effective_aio.qemu_arg()
        ),
    ]);

    match cfg.block_bus {
        BlockBus::VirtioBlk => {
            args.extend([
                "-device".to_string(),
                "virtio-blk-pci,drive=drive0,iothread=iothread0,discard-granularity=65536,bootindex=2"
                    .to_string(),
            ]);
        }
        BlockBus::VirtioScsi => {
            args.extend([
                "-device".to_string(),
                "virtio-scsi-pci,id=scsi0,iothread=iothread0".to_string(),
                "-device".to_string(),
                "scsi-hd,bus=scsi0.0,drive=drive0,discard_granularity=65536,rotation_rate=1,bootindex=2"
                    .to_string(),
            ]);
        }
    }

    // 6. OS-specific devices (Linux Guest Agent/Balloon/virtio-fs, Windows swtpm + virtio-win.iso, macOS OpenCore + AppleSMC)
    match cfg.os {
        GuestOsKind::Linux => {
            args.extend([
                "-device".to_string(),
                "virtio-balloon-pci,id=balloon0,deflate-on-oom=on".to_string(),
                "-device".to_string(),
                "virtio-rng-pci".to_string(),
            ]);
        }
        GuestOsKind::Windows11 => {
            args.extend([
                "-rtc".to_string(),
                "base=localtime,clock=host,driftfix=slew".to_string(),
                "-device".to_string(),
                "virtio-balloon-pci,id=balloon0".to_string(),
            ]);
            if let Some(tpm_sock) = &swtpm_socket {
                args.extend([
                    "-chardev".to_string(),
                    format!("socket,id=chrtpm,path={}", tpm_sock.display()),
                    "-tpmdev".to_string(),
                    "emulator,id=tpm0,chardev=chrtpm".to_string(),
                    "-device".to_string(),
                    "tpm-tis,tpmdev=tpm0".to_string(),
                ]);
            }
            if let Some(vwin_iso) = &cfg.virtio_win_iso {
                args.extend([
                    "-drive".to_string(),
                    format!(
                        "file={},media=cdrom,readonly=on,if=none,id=vwin0",
                        vwin_iso.display()
                    ),
                    "-device".to_string(),
                    "ide-cd,bus=ide.1,drive=vwin0".to_string(),
                ]);
            }
        }
        GuestOsKind::MacOs => {
            let mac = cfg
                .macos
                .as_ref()
                .ok_or_else(|| "macOS VM profile requires MacOsGuestOptions".to_string())?;
            if !mac.apple_license_acknowledged {
                return Err(
                    "macOS boot blocked: Apple hardware SLA notice must be explicitly acknowledged"
                        .to_string(),
                );
            }
            if !hw.kvm.kvm_ignore_msrs {
                advisories.push(
                    "Host /sys/module/kvm/parameters/ignore_msrs is not 1; kerno-init enables ignore_msrs=1 on bare metal"
                        .to_string(),
                );
            }
            args.extend([
                "-device".to_string(),
                format!("isa-applesmc,osk={}", mac.applesmc_osk),
                "-smbios".to_string(),
                "type=2".to_string(),
                "-drive".to_string(),
                format!(
                    "file={},if=none,id=opencore0,format=qcow2,readonly=on",
                    mac.opencore_qcow2.display()
                ),
                "-device".to_string(),
                "virtio-blk-pci,drive=opencore0,bootindex=1".to_string(),
            ]);
            if let Some(recovery) = &mac.recovery_media {
                args.extend([
                    "-drive".to_string(),
                    format!(
                        "file={},if=none,id=macrec0,format=raw,readonly=on",
                        recovery.display()
                    ),
                    "-device".to_string(),
                    "ide-hd,bus=ide.1,drive=macrec0".to_string(),
                ]);
            }
        }
    }

    if let Some(iso) = &cfg.installer_iso {
        args.extend([
            "-drive".to_string(),
            format!(
                "file={},media=cdrom,readonly=on,if=none,id=installcd0",
                iso.display()
            ),
            "-device".to_string(),
            "ide-cd,bus=ide.0,drive=installcd0,bootindex=0".to_string(),
        ]);
    }

    // 7. Networking (`vhost-net` bare-metal TAP or `user` NAT)
    match &cfg.network {
        NetworkMode::VhostTap { tap_interface } => {
            args.extend([
                "-netdev".to_string(),
                format!("tap,id=net0,ifname={tap_interface},script=no,downscript=no,vhost=on"),
            ]);
        }
        NetworkMode::UserNat { ssh_forward_port } => {
            let fwd = ssh_forward_port
                .map(|p| format!(",hostfwd=tcp:127.0.0.1:{p}-:22"))
                .unwrap_or_default();
            args.extend(["-netdev".to_string(), format!("user,id=net0{fwd}")]);
        }
    }

    let nic_model = if cfg.os == GuestOsKind::MacOs {
        "vmxnet3"
    } else {
        "virtio-net-pci"
    };
    args.extend([
        "-device".to_string(),
        format!("{nic_model},netdev=net0,mac={}", cfg.mac_address),
    ]);

    // 8. Host-Guest Shared Folder (`virtio-fs`)
    if let Some(share) = &cfg.virtio_fs {
        args.extend([
            "-chardev".to_string(),
            format!(
                "socket,id=chrfs0,path={}",
                share.vhost_user_socket.display()
            ),
            "-device".to_string(),
            format!(
                "vhost-user-fs-pci,queue-size=1024,chardev=chrfs0,tag={}",
                share.tag
            ),
        ]);
    }

    // 9. USB XHCI + Keyboard/Tablet + USB Passthrough rules
    args.extend([
        "-device".to_string(),
        "qemu-xhci,id=xhci0".to_string(),
        "-device".to_string(),
        "usb-kbd,bus=xhci0.0".to_string(),
        "-device".to_string(),
        "usb-tablet,bus=xhci0.0".to_string(),
    ]);
    for usb in &cfg.usb_passthrough {
        args.extend([
            "-device".to_string(),
            format!(
                "usb-host,bus=xhci0.0,vendorid=0x{:04x},productid=0x{:04x}",
                usb.vendor_id, usb.product_id
            ),
        ]);
    }

    // 10. VFIO PCIe GPU Passthrough vs Zero-Host-GPU Virtual Framebuffer
    if cfg.vfio_devices.is_empty() {
        let vga_dev = if cfg.os == GuestOsKind::Linux {
            "virtio-gpu-pci"
        } else {
            "VGA,vgamem_mb=64"
        };
        args.extend([
            "-display".to_string(),
            "none".to_string(),
            "-device".to_string(),
            vga_dev.to_string(),
        ]);
    } else {
        // Keep physical GPU 100% dedicated to VFIO; retain lightweight secondary virtual display for QMP console fallback unless macOS Metal exclusive
        args.extend(["-display".to_string(), "none".to_string()]);
        for vfio in &cfg.vfio_devices {
            if let Some(audio_bdf) = &vfio.companion_audio_bdf {
                args.extend([
                    "-device".to_string(),
                    format!("vfio-pci,host={},multifunction=on", vfio.bdf),
                    "-device".to_string(),
                    format!("vfio-pci,host={audio_bdf}"),
                ]);
            } else {
                args.extend(["-device".to_string(), format!("vfio-pci,host={}", vfio.bdf)]);
            }
        }
    }

    // 11. Direct QMP Unix Control Socket & QEMU Guest Agent (`guest-fstrim`) Socket
    args.extend([
        "-qmp".to_string(),
        format!("unix:{},server=on,wait=off", qmp_socket.display()),
        "-device".to_string(),
        "virtio-serial-pci,id=vser0".to_string(),
        "-chardev".to_string(),
        format!(
            "socket,path={},server=on,wait=off,id=qga0",
            qga_socket.display()
        ),
        "-device".to_string(),
        "virtserialport,bus=vser0.0,chardev=qga0,name=org.qemu.guest_agent.0".to_string(),
    ]);

    Ok(BuiltQemuCommand {
        binary,
        args,
        qmp_socket,
        qga_socket,
        swtpm_socket,
        advisories,
    })
}

fn build_cpu_arg(
    cfg: &VmConfig,
    hw: &HardwareReport,
    advisories: &mut Vec<String>,
) -> Result<String, String> {
    let pdpe_flag = if hw.cpu.features.pdpe1gb {
        ",pdpe1gb=on"
    } else {
        ""
    };
    let invtsc_flag = if hw.cpu.features.invtsc {
        ",+invtsc"
    } else {
        ""
    };

    match cfg.os {
        GuestOsKind::Linux => Ok(format!("host,migratable=off{pdpe_flag}{invtsc_flag}")),
        GuestOsKind::Windows11 => {
            let vfio_hide = if !cfg.vfio_devices.is_empty() {
                ",kvm=off,hv_vendor_id=KernoVMM"
            } else {
                ""
            };
            Ok(format!(
                "host,migratable=off{pdpe_flag}{invtsc_flag},hv_relaxed,hv_vapic,hv_spinlocks=0x1fff,hv_time,hv_vpindex,hv_synic,hv_stimer,hv_reset,hv_runtime{vfio_hide}"
            ))
        }
        GuestOsKind::MacOs => {
            if !hw.cpu.features.avx2 {
                return Err(
                    "macOS Monterey -> Tahoe requires AVX2 (x86-64-v3) on the host CPU".to_string(),
                );
            }
            match hw.cpu.vendor {
                CpuVendor::Intel => Ok(
                    "host,vendor=GenuineIntel,vmware-cpuid-freq=on,+invtsc,+avx2,+bmi1,+bmi2,+fma"
                        .to_string(),
                ),
                CpuVendor::Amd => {
                    advisories.push(
                        "AMD Zen 2+ host detected: applying Cascadelake-Server GenuineIntel CPUID profile with AVX2/FMA/BMI2 for XNU kernel compatibility"
                            .to_string(),
                    );
                    Ok(
                        "Cascadelake-Server,vendor=GenuineIntel,vmware-cpuid-freq=on,-hle,-rtm,+avx,+avx2,+bmi1,+bmi2,+fma,+f16c,+movbe,+xsave,+xsaveopt,+invtsc"
                            .to_string(),
                    )
                }
                CpuVendor::Unknown(_) => Ok(
                    "Cascadelake-Server,vendor=GenuineIntel,vmware-cpuid-freq=on,+avx2,+fma,+bmi2"
                        .to_string(),
                ),
            }
        }
    }
}
