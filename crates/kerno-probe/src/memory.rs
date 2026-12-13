use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryProbe {
    pub total_mb: u64,
    pub available_mb: u64,
    pub free_mb: u64,
    pub swap_total_mb: u64,
    pub hugepage_size_kb: u64,
    pub hugepages_total: u64,
    pub hugepages_free: u64,
    pub hugepages_reserved: u64,
    pub hugetlbfs_mounted: bool,
    pub self_rss_kb: u64,
}

impl MemoryProbe {
    pub fn hugepages_free_mb(&self) -> u64 {
        (self.hugepages_free * self.hugepage_size_kb) / 1024
    }

    pub fn self_rss_mb_f64(&self) -> f64 {
        self.self_rss_kb as f64 / 1024.0
    }
}

pub fn probe_host_memory() -> MemoryProbe {
    let meminfo_raw = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mut probe = parse_meminfo_str(&meminfo_raw);
    probe.hugetlbfs_mounted = fs::read_to_string("/proc/mounts")
        .map(|m| m.lines().any(|l| l.contains("hugetlbfs")))
        .unwrap_or(false);
    probe.self_rss_kb = probe_self_rss_kb();
    probe
}

pub fn parse_meminfo_str(content: &str) -> MemoryProbe {
    let mut mem_total_kb = 0u64;
    let mut mem_avail_kb = 0u64;
    let mut mem_free_kb = 0u64;
    let mut swap_total_kb = 0u64;
    let mut hugepage_size_kb = 2048u64;
    let mut hugepages_total = 0u64;
    let mut hugepages_free = 0u64;
    let mut hugepages_rsvd = 0u64;

    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(val_str) = parts.next() else {
            continue;
        };
        let Ok(val) = val_str.parse::<u64>() else {
            continue;
        };
        match key {
            "MemTotal:" => mem_total_kb = val,
            "MemAvailable:" => mem_avail_kb = val,
            "MemFree:" => mem_free_kb = val,
            "SwapTotal:" => swap_total_kb = val,
            "Hugepagesize:" => hugepage_size_kb = val,
            "HugePages_Total:" => hugepages_total = val,
            "HugePages_Free:" => hugepages_free = val,
            "HugePages_Rsvd:" => hugepages_rsvd = val,
            _ => {}
        }
    }

    if mem_avail_kb == 0 {
        mem_avail_kb = mem_free_kb;
    }

    MemoryProbe {
        total_mb: mem_total_kb / 1024,
        available_mb: mem_avail_kb / 1024,
        free_mb: mem_free_kb / 1024,
        swap_total_mb: swap_total_kb / 1024,
        hugepage_size_kb,
        hugepages_total,
        hugepages_free,
        hugepages_reserved: hugepages_rsvd,
        hugetlbfs_mounted: false,
        self_rss_kb: 0,
    }
}

/// Reads current process resident set size (RSS) in KiB directly from `/proc/self/statm`.
pub fn probe_self_rss_kb() -> u64 {
    let Ok(statm) = fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let resident_pages = statm
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let page_size_kb = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64 / 1024;
    resident_pages * page_size_kb
}
