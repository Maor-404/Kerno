use kerno_ml::evaluate_hardware;
use kerno_probe::{GateMode, probe_host, probe_self_rss_kb};
use kerno_ui::{DisplayBackendPreference, run_workstation_app};
use std::path::PathBuf;
use std::process::ExitCode;

fn default_dirs() -> (PathBuf, PathBuf) {
    if unsafe { libc::geteuid() } == 0 {
        (
            PathBuf::from("/var/lib/kerno/vms"),
            PathBuf::from("/run/kerno"),
        )
    } else {
        let base = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join(".local/share/kerno");
        (base.join("vms"), base.join("run"))
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut pool_dir, mut runtime_dir) = default_dirs();
    let mut backend_pref = DisplayBackendPreference::Auto;
    let mut gate_mode = if std::process::id() == 1 {
        GateMode::StrictBareMetal
    } else {
        GateMode::DevWorkstation
    };

    let mut idx = 0usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "--version" | "-V" => {
                println!(
                    "kerno {} (Universal x86-64-v3 Intel Coffee Lake+ / AMD Zen 2+ Native Hypervisor)",
                    env!("CARGO_PKG_VERSION")
                );
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!(
                    "Kerno v{} — Bare-Metal Type-1 KVM Hypervisor & Native Web 1.0 Workstation\n\
                     Usage: kerno [OPTIONS]\n\n\
                     Options:\n  \
                       --backend <auto|kms|winit>   Select Slint CPU software renderer backend\n  \
                       --pool-dir <PATH>            Sparse QCOW2 VM pool directory\n  \
                       --strict-gate                Enforce bare-metal VT-x/SVM + EPT/NPT + x86-64-v3 gate\n  \
                       --check-cpu                  Verify host x86-64-v3 & KVM CPUID gate and exit\n  \
                       --advisor                    Run pure-Rust GBDT Tri-OS Hardware Advisor CLI report\n  \
                       --probe-json                 Emit full hardware probe + ML readiness JSON\n  \
                       --version                    Print version banner",
                    env!("CARGO_PKG_VERSION")
                );
                return ExitCode::SUCCESS;
            }
            "--strict-gate" => {
                gate_mode = GateMode::StrictBareMetal;
            }
            "--backend" => {
                idx += 1;
                if let Some(val) = args.get(idx) {
                    backend_pref = match val.as_str() {
                        "kms" | "linuxkms" => DisplayBackendPreference::LinuxKms,
                        "winit" | "desktop" => DisplayBackendPreference::DesktopWinit,
                        _ => DisplayBackendPreference::Auto,
                    };
                }
            }
            "--pool-dir" => {
                idx += 1;
                if let Some(val) = args.get(idx) {
                    pool_dir = PathBuf::from(val);
                    runtime_dir = pool_dir.join("run");
                }
            }
            "--check-cpu" => {
                let hw = probe_host(&pool_dir, gate_mode);
                let rss_mb = probe_self_rss_kb() as f64 / 1024.0;
                println!(
                    "CPU      : {} ({})\n\
                     Gate     : {} (x86-64-v3={}, virt={}, slat={})\n\
                     Cores    : {} physical / {} logical ({} CCDs)\n\
                     Host RSS : {:.2} MB (< 35.00 MB invariant)",
                    hw.cpu.brand_string,
                    hw.cpu.vendor.short_label(),
                    hw.gate.status_badge,
                    hw.gate.x86_64_v3_ok,
                    hw.gate.hw_virt_ok,
                    hw.gate.slat_ok,
                    hw.cpu.physical_cores,
                    hw.cpu.logical_threads,
                    hw.cpu.ccd_count,
                    rss_mb
                );
                return if hw.gate.passed {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(2)
                };
            }
            "--advisor" => {
                let hw = probe_host(&pool_dir, gate_mode);
                let rec = evaluate_hardware(&hw);
                let rss_mb = probe_self_rss_kb() as f64 / 1024.0;
                println!(
                    "=== KERNO ML HARDWARE ADVISOR (Model: {} B | Latency: {} us | RSS: {:.2} MB) ===",
                    rec.model_size_bytes, rec.inference_micros, rss_mb
                );
                for row in rec.rows() {
                    println!(
                        "  {:<14} | {:>3}% ({:<7}) | {} vCPU, {} MB RAM, {} GB Thin QCOW2 | {}",
                        row.os.short_name(),
                        row.confidence_pct,
                        row.tier.label(),
                        row.recommended_vcpus,
                        row.recommended_ram_mb,
                        row.recommended_virtual_disk_gb,
                        row.bottleneck_explanation
                    );
                }
                return ExitCode::SUCCESS;
            }
            "--probe-json" => {
                let hw = probe_host(&pool_dir, gate_mode);
                let rec = evaluate_hardware(&hw);
                let payload = serde_json::json!({
                    "hardware": hw,
                    "advisor": rec,
                    "self_rss_kb": probe_self_rss_kb(),
                });
                println!("{}", serde_json::to_string_pretty(&payload).unwrap());
                return ExitCode::SUCCESS;
            }
            _ => {}
        }
        idx += 1;
    }

    match run_workstation_app(pool_dir, runtime_dir, backend_pref, gate_mode) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kerno error: {e}");
            ExitCode::FAILURE
        }
    }
}
