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

/// Asking for it again would count one more user of it each time.
#[cfg(target_os = "macos")]
#[allow(deprecated)] // only moved to another crate
static HOST: std::sync::LazyLock<libc::mach_port_t> =
    // SAFETY: no memory is involved.
    std::sync::LazyLock::new(|| unsafe { libc::mach_host_self() });

#[cfg(target_os = "macos")]
pub fn memory() -> Option<Memory> {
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

/// What programs can still get. Windows promises each of them its memory, so they
/// fail once all is promised, even if some isn't used.
#[cfg(windows)]
pub fn memory() -> Option<Memory> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is writable for the length that it names.
    if unsafe { GlobalMemoryStatusEx(&raw mut status) } == 0 {
        return None;
    }
    Some(Memory {
        total: status.ullTotalPhys,
        available: status.ullAvailPhys.min(status.ullAvailPageFile),
    })
}

#[cfg(target_os = "linux")]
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

/// Whether macOS itself says that memory is about to run out. It then ends programs.
#[cfg(target_os = "macos")]
pub fn memory_is_critical() -> Option<bool> {
    // 1 is normal, 2 a warning.
    let level: i32 = crate::process::sysctl(c"kern.memorystatus_vm_pressure_level")?;
    Some(level >= 4)
}

/// Whether Windows itself says that memory is running out.
#[cfg(windows)]
pub fn memory_is_critical() -> Option<bool> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        CreateMemoryResourceNotification, LowMemoryResourceNotification,
        QueryMemoryResourceNotification,
    };
    // SAFETY: no memory is involved.
    let low = unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) };
    if low.is_null() {
        return None;
    }
    let mut is_low = 0;
    // SAFETY: `low` is open and `is_low` is writable for the call.
    let done = unsafe { QueryMemoryResourceNotification(low, &raw mut is_low) };
    // SAFETY: it is open, and nobody uses it afterwards.
    unsafe { CloseHandle(low) };
    (done != 0).then_some(is_low != 0)
}

/// How long the processors worked since the machine started, and how long they
/// could have, in units of the system.
#[derive(Debug, Clone, Copy)]
pub struct Work {
    pub busy: u64,
    pub all: u64,
}

impl Work {
    /// In percent, since an earlier look.
    pub fn since(&self, before: &Self) -> Option<u8> {
        // macOS counts with 32 bits and begins again after months.
        let all = self.all.checked_sub(before.all).filter(|all| *all > 0)?;
        let busy = self.busy.checked_sub(before.busy)?.min(all);
        Some((u128::from(busy) * 100 / u128::from(all)) as u8)
    }
}

#[cfg(target_os = "macos")]
pub fn work() -> Option<Work> {
    let mut ticks = [0u32; libc::CPU_STATE_MAX as usize];
    let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: `ticks` is writable for `count` numbers.
    let result = unsafe {
        libc::host_statistics(
            *HOST,
            libc::HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &raw mut count,
        )
    };
    if result != libc::KERN_SUCCESS {
        return None;
    }
    let all = ticks.iter().copied().map(u64::from).sum::<u64>();
    let idle = u64::from(ticks[libc::CPU_STATE_IDLE as usize]);
    Some(Work {
        busy: all - idle,
        all,
    })
}

#[cfg(windows)]
pub fn work() -> Option<Work> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetActiveProcessorGroupCount, GetSystemTimes};
    // With more than 64 processors there are several groups, and the times are only
    // those of one.
    // SAFETY: no memory is involved.
    if unsafe { GetActiveProcessorGroupCount() } != 1 {
        return None;
    }
    let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
    // SAFETY: all three are writable for the call.
    if unsafe { GetSystemTimes(&raw mut idle, &raw mut kernel, &raw mut user) } == 0 {
        return None;
    }
    let number =
        |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    // The kernel's time contains the idle one.
    let all = number(kernel) + number(user);
    Some(Work {
        busy: all.saturating_sub(number(idle)),
        all,
    })
}

/// How long this machine has been up, without the time that it slept.
#[cfg(windows)]
pub fn uptime() -> std::time::Duration {
    use windows_sys::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime;
    let mut time = 0;
    // SAFETY: `time` is writable for the call. If it fails, it stays 0.
    unsafe { QueryUnbiasedInterruptTime(&raw mut time) };
    std::time::Duration::from_nanos(time.saturating_mul(100))
}

/// Text as Windows takes it.
#[cfg(windows)]
pub fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    text.encode_wide().chain([0]).collect()
}

#[cfg(target_os = "linux")]
pub fn work() -> Option<Work> {
    parse_work(&std::fs::read_to_string("/proc/stat").ok()?)
}

/// 1-minute and 5-minute load averages, rounded to two decimal places.
#[cfg(target_os = "linux")]
pub fn load() -> Option<[f64; 2]> {
    parse_loadavg(&std::fs::read_to_string("/proc/loadavg").ok()?)
}

#[cfg(any(target_os = "linux", test))]
fn parse_loadavg(text: &str) -> Option<[f64; 2]> {
    let mut parts = text.split_whitespace();
    let one: f64 = parts.next()?.parse().ok()?;
    let five: f64 = parts.next()?.parse().ok()?;
    if !one.is_finite() || !five.is_finite() || one < 0.0 || five < 0.0 {
        return None;
    }
    let round = |v: f64| (v * 100.0).round() / 100.0;
    Some([round(one), round(five)])
}

/// 1-minute and 5-minute load averages, rounded to two decimal places.
#[cfg(target_os = "macos")]
pub fn load() -> Option<[f64; 2]> {
    let mut values = [0.0f64; 2];
    // SAFETY: `values` holds two `f64` slots for `getloadavg`.
    let got = unsafe { libc::getloadavg(values.as_mut_ptr(), 2) };
    if got < 2 || values.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return None;
    }
    let round = |v: f64| (v * 100.0).round() / 100.0;
    Some([round(values[0]), round(values[1])])
}

/// Windows has no POSIX load average.
#[cfg(windows)]
pub fn load() -> Option<[f64; 2]> {
    None
}

#[cfg(target_os = "linux")]
fn parse_work(stat: &str) -> Option<Work> {
    let line = stat.lines().find_map(|line| line.strip_prefix("cpu "))?;
    // What comes after the eighth is contained in the first two.
    let times: Vec<u64> = line
        .split_whitespace()
        .take(8)
        .map(|time| time.parse().ok())
        .collect::<Option<_>>()?;
    let all = times.iter().sum::<u64>();
    // Idle, and waiting for a disk.
    let idle = times.get(3)? + times.get(4)?;
    Some(Work {
        busy: all - idle,
        all,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_is_known() {
        // SAFETY: no memory is involved.
        #[cfg(windows)]
        if unsafe { windows_sys::Win32::System::Threading::GetActiveProcessorGroupCount() } > 1 {
            assert!(work().is_none());
            return;
        }
        let work = work().unwrap();
        assert!(work.all > 0 && work.busy <= work.all, "{work:?}");
    }

    #[test]
    fn work_is_compared_with_an_earlier_look() {
        let work = |busy, all| Work { busy, all };
        assert_eq!(work(150, 300).since(&work(100, 200)), Some(50));
        assert_eq!(work(150, 200).since(&work(100, 200)), None);
        assert_eq!(work(1, 2).since(&work(100, 200)), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn waiting_for_a_disk_is_no_work() {
        let stat = "cpu  10 20 30 400 50 6 7 8 9 9\ncpu0 1 1 1 1 1 1 1 1 1 1\n";
        let work = parse_work(stat).unwrap();
        assert_eq!((work.busy, work.all), (81, 531));
        assert!(parse_work("cpu  10 20\n").is_none());
    }

    #[test]
    fn memory_is_known() {
        let memory = memory().unwrap();
        assert!(memory.total > 1 << 28, "{memory:?}");
        assert!(memory.available > 0 && memory.available <= memory.total);
    }

    #[test]
    fn loadavg_parses_and_rejects_bad_values() {
        assert_eq!(
            parse_loadavg("1.234 0.567 0.12 1/100 999\n"),
            Some([1.23, 0.57])
        );
        assert_eq!(parse_loadavg("0.00 0.00"), Some([0.0, 0.0]));
        assert_eq!(parse_loadavg("-1.0 0.5"), None);
        assert_eq!(parse_loadavg("NaN 0.5"), None);
        assert_eq!(parse_loadavg("only-one"), None);
        #[cfg(unix)]
        {
            let [one, five] = load().unwrap();
            assert!(one >= 0.0 && five >= 0.0);
        }
        #[cfg(windows)]
        assert!(load().is_none());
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
