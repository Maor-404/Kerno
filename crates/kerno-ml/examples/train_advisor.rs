use kerno_ml::{BENCHMARK_DATASET_CSV, TriOsGbdtBundle, evaluate_hardware};
use kerno_probe::fixtures;
use std::fs;
use std::path::PathBuf;

fn main() {
    let bundle = TriOsGbdtBundle::train_from_csv(BENCHMARK_DATASET_CSV);
    let krml_bytes = bundle.to_krml_bytes();

    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models");
    fs::create_dir_all(&out_dir).expect("create models directory");
    let out_path = out_dir.join("tri_os_advisor.krml");
    fs::write(&out_path, &krml_bytes).expect("write tri_os_advisor.krml");

    println!(
        "Kerno Pure-Rust GBDT Trainer: wrote {} bytes (< 1 MB budget) to {}",
        krml_bytes.len(),
        out_path.display()
    );

    let profiles = [
        (
            "Intel Coffee Lake + RX 6800 XT",
            fixtures::intel_coffee_lake_rx6800_workstation(),
        ),
        (
            "Intel Raptor Lake + RTX 4090",
            fixtures::intel_raptor_lake_rtx4090_workstation(),
        ),
        (
            "AMD Zen 2 Ryzen 3900X + RX 580",
            fixtures::amd_zen2_ryzen_rx580_workstation(),
        ),
        (
            "AMD Zen 3 Low-RAM MiniPC",
            fixtures::amd_zen3_low_ram_minipc(),
        ),
    ];

    for (name, hw) in profiles {
        let rec = evaluate_hardware(&hw);
        println!(
            "  [{name}] ({} us) -> Linux: {}% ({}) | Win11: {}% ({}) | macOS: {}% ({})",
            rec.inference_micros,
            rec.linux.confidence_pct,
            rec.linux.tier.label(),
            rec.windows.confidence_pct,
            rec.windows.tier.label(),
            rec.macos.confidence_pct,
            rec.macos.tier.label(),
        );
    }
}
