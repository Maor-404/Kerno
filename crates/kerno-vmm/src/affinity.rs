use std::mem;

/// Pins a Linux process or vCPU thread (`tid`) strictly to the specified logical host CPU core IDs via `sched_setaffinity`.
pub fn pin_thread_to_cores(pid_or_tid: i32, cores: &[u32]) -> Result<(), String> {
    if cores.is_empty() {
        return Err("Core affinity mask cannot be empty".to_string());
    }
    let mut set: libc::cpu_set_t = unsafe { mem::zeroed() };
    unsafe {
        libc::CPU_ZERO(&mut set);
        for &core in cores {
            if (core as usize) < libc::CPU_SETSIZE as usize {
                libc::CPU_SET(core as usize, &mut set);
            }
        }
    }
    let rc = unsafe {
        libc::sched_setaffinity(
            pid_or_tid as libc::pid_t,
            mem::size_of::<libc::cpu_set_t>(),
            &set,
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!(
            "sched_setaffinity(tid={pid_or_tid}, cores={cores:?}) failed: {err}"
        ));
    }
    Ok(())
}

/// Reads back the active `sched_getaffinity` CPU set of a Linux process or thread.
pub fn get_thread_affinity(pid_or_tid: i32) -> Result<Vec<u32>, String> {
    let mut set: libc::cpu_set_t = unsafe { mem::zeroed() };
    let rc = unsafe {
        libc::sched_getaffinity(
            pid_or_tid as libc::pid_t,
            mem::size_of::<libc::cpu_set_t>(),
            &mut set,
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("sched_getaffinity(tid={pid_or_tid}) failed: {err}"));
    }
    let mut active = Vec::new();
    for core in 0..(libc::CPU_SETSIZE as usize).min(512) {
        let is_set = unsafe { libc::CPU_ISSET(core, &set) };
        if is_set {
            active.push(core as u32);
        }
    }
    Ok(active)
}
