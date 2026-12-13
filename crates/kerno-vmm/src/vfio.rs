use std::fs;
use std::path::Path;

/// Enables `/sys/module/kvm/parameters/ignore_msrs=1` on bare metal (essential for macOS XNU MSR probes on Intel & AMD KVM).
pub fn ensure_kvm_ignore_msrs() -> Result<bool, String> {
    let path = Path::new("/sys/module/kvm/parameters/ignore_msrs");
    if !path.exists() {
        return Ok(false);
    }
    let current = fs::read_to_string(path).unwrap_or_default();
    if matches!(current.trim(), "Y" | "y" | "1") {
        return Ok(true);
    }
    fs::write(path, "1\n").map_err(|e| format!("write ignore_msrs=1: {e}"))?;
    Ok(true)
}

/// Allocates 2 MiB HugePages on the host kernel via `/proc/sys/vm/nr_hugepages`.
pub fn allocate_host_hugepages_2m(target_pages: u64) -> Result<u64, String> {
    let path = Path::new("/proc/sys/vm/nr_hugepages");
    fs::write(path, format!("{target_pages}\n"))
        .map_err(|e| format!("write nr_hugepages={target_pages}: {e}"))?;
    let actual = fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    Ok(actual)
}

/// Binds a PCIe BDF device (e.g. `0000:01:00.0`) to `vfio-pci` using Linux sysfs `driver_override`.
pub fn bind_pci_to_vfio(bdf: &str) -> Result<String, String> {
    validate_pci_bdf(bdf)?;
    let dev_dir = Path::new("/sys/bus/pci/devices").join(bdf);
    if !dev_dir.exists() {
        return Err(format!(
            "PCI device {bdf} not found in /sys/bus/pci/devices"
        ));
    }

    // 1. Set driver_override = vfio-pci
    fs::write(dev_dir.join("driver_override"), "vfio-pci\n")
        .map_err(|e| format!("set driver_override on {bdf}: {e}"))?;

    // 2. Unbind from current host driver (e.g. amdgpu / nvidia) if bound
    let driver_link = dev_dir.join("driver");
    if driver_link.exists() {
        let current_drv = fs::read_link(&driver_link)
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_default();
        if current_drv == "vfio-pci" {
            return Ok(format!("{bdf} already bound to vfio-pci"));
        }
        fs::write(driver_link.join("unbind"), format!("{bdf}\n"))
            .map_err(|e| format!("unbind {bdf} from {current_drv}: {e}"))?;
    }

    // 3. Trigger vfio-pci probe
    fs::write("/sys/bus/pci/drivers_probe", format!("{bdf}\n"))
        .map_err(|e| format!("drivers_probe {bdf}: {e}"))?;

    Ok(format!("Bound {bdf} -> vfio-pci"))
}

/// Releases `vfio-pci` override on a PCIe device and re-probes its native host driver.
pub fn unbind_pci_from_vfio(bdf: &str) -> Result<String, String> {
    validate_pci_bdf(bdf)?;
    let dev_dir = Path::new("/sys/bus/pci/devices").join(bdf);
    if !dev_dir.exists() {
        return Err(format!("PCI device {bdf} not found"));
    }
    let _ = fs::write(dev_dir.join("driver/unbind"), format!("{bdf}\n"));
    fs::write(dev_dir.join("driver_override"), "\n")
        .map_err(|e| format!("clear driver_override on {bdf}: {e}"))?;
    fs::write("/sys/bus/pci/drivers_probe", format!("{bdf}\n"))
        .map_err(|e| format!("re-probe host driver for {bdf}: {e}"))?;
    Ok(format!("Released {bdf} back to host driver"))
}

pub fn validate_pci_bdf(bdf: &str) -> Result<(), String> {
    let valid = bdf.len() >= 7
        && bdf
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
    if !valid {
        return Err(format!("Invalid PCI BDF identifier: {bdf}"));
    }
    Ok(())
}
