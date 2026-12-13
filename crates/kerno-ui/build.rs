fn main() {
    let config = slint_build::CompilerConfiguration::new();
    slint_build::compile_with_config("ui/workstation.slint", config)
        .expect("Failed to compile Kerno Web 1.0 Slint UI");
}
