//! What this machine has.

/// Bytes of memory in this machine, and how many of them a command could get
/// without pushing others out.
#[derive(Debug, Clone, Copy)]
pub struct Memory {
    pub total: u64,
    pub available: u64,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    /// The size of the pages that the system counts. Those of a program made for
    /// Intel are smaller on Apple silicon.
    safe static vm_kernel_page_size: libc::vm_size_t;
}

#[cfg(target_os = "macos")]
pub fn memory() -> Option<Memory> {
    /// Asking for it again would count one more user of it each time.
    #[allow(deprecated)] // only moved to another crate
    static HOST: std::sync::LazyLock<libc::mach_port_t> =
        // SAFETY: no memory is involved.
        std::sync::LazyLock::new(|| unsafe { libc::mach_host_self() });
    let total = crate::process::sysctl::<u64>(c"hw.memsize")?;
    // SAFETY: an all-zero value of this plain C struct is valid.
    let mut pages: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `pages` is writable for `count` numbers.
    let result = unsafe {
        libc::host_statistics64(
            *HOST,
            libc::HOST_VM_INFO64,
            (&raw mut pages).cast(),
            &raw mut count,
        )
    };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    let page = vm_kernel_page_size as u64;
    Some(Memory {
        total,
        available: (available_pages(&pages) * page).min(total),
    })
}

/// Pages that are free, or a copy of what is on the disk, or of no use to their
/// owner. What programs use counts as taken even if they haven't touched it for
/// a while. `kern.memorystatus_level` takes that for available.
#[cfg(target_os = "macos")]
fn available_pages(pages: &libc::vm_statistics64) -> u64 {
    // The free ones include those read ahead from the disk, which are counted
    // again as copies.
    u64::from(pages.free_count.saturating_sub(pages.speculative_count))
        + u64::from(pages.external_page_count)
        + u64::from(pages.purgeable_count)
}

#[cfg(not(target_os = "macos"))]
pub fn memory() -> Option<Memory> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let value = |name: &str| -> Option<u64> {
        let line = info.lines().find_map(|line| line.strip_prefix(name))?;
        let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kib * 1024)
    };
    Some(Memory {
        total: value("MemTotal:")?,
        available: value("MemAvailable:")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_known() {
        let memory = memory().unwrap();
        assert!(memory.total > 1 << 28, "{memory:?}");
        assert!(memory.available > 0 && memory.available <= memory.total);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn memory_that_programs_use_is_not_available() {
        // SAFETY: an all-zero value of this plain C struct is valid.
        let mut pages: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        pages.free_count = 100;
        pages.speculative_count = 30;
        pages.external_page_count = 50;
        pages.purgeable_count = 7;
        assert_eq!(available_pages(&pages), 127);
        pages.active_count = 1000;
        pages.inactive_count = 1000;
        pages.wire_count = 1000;
        pages.internal_page_count = 1950;
        pages.compressor_page_count = 1000;
        assert_eq!(available_pages(&pages), 127);
    }
}
