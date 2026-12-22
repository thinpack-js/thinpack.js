#[cfg(unix)]
mod unix {
    use thinpack_core::uv::io_error_to_uv;
    use thinpack_ops::{JsErrorBox, OpValue};

    #[cfg(target_vendor = "apple")]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "macOS mode_t is u16; umask only reads the low permission bits"
    )]
    const fn umask_mode(mask: i32) -> libc::mode_t {
        mask.cast_unsigned() as libc::mode_t
    }

    #[cfg(not(target_vendor = "apple"))]
    const fn umask_mode(mask: i32) -> libc::mode_t {
        mask.cast_unsigned()
    }

    #[cfg(target_vendor = "apple")]
    fn umask_value(mode: libc::mode_t) -> i32 {
        i32::from(mode)
    }

    #[cfg(not(target_vendor = "apple"))]
    const fn umask_value(mode: libc::mode_t) -> i32 {
        mode.cast_signed()
    }

    pub(crate) fn umask(mask: i32) -> i32 {
        // SAFETY: `umask` only reads and replaces the process umask; every bit pattern is valid.
        let previous = unsafe {
            if mask >= 0 {
                libc::umask(umask_mode(mask))
            } else {
                let current = libc::umask(0);
                libc::umask(current);
                current
            }
        };
        umask_value(previous)
    }

    pub(crate) fn ids() -> OpValue {
        OpValue::Array(vec![
            // SAFETY: `getuid` takes no arguments and cannot fail.
            OpValue::Number(f64::from(unsafe { libc::getuid() })),
            // SAFETY: `getgid` takes no arguments and cannot fail.
            OpValue::Number(f64::from(unsafe { libc::getgid() })),
            // SAFETY: `geteuid` takes no arguments and cannot fail.
            OpValue::Number(f64::from(unsafe { libc::geteuid() })),
            // SAFETY: `getegid` takes no arguments and cannot fail.
            OpValue::Number(f64::from(unsafe { libc::getegid() })),
        ])
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn rss() -> u64 {
        use std::io::Read as _;
        use std::sync::LazyLock;

        static PAGE_SIZE: LazyLock<u64> = LazyLock::new(|| {
            // SAFETY: `sysconf(_SC_PAGESIZE)` has no preconditions and returns the page size or -1.
            let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            u64::try_from(size).unwrap_or(0)
        });

        let Ok(mut file) = std::fs::File::open("/proc/self/statm") else {
            return 0;
        };
        let mut buffer = [0u8; 256];
        let Ok(read) = file.read(&mut buffer) else {
            return 0;
        };
        let Ok(text) = std::str::from_utf8(&buffer[..read]) else {
            return 0;
        };
        let pages = text
            .split_ascii_whitespace()
            .nth(1)
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        pages.saturating_mul(*PAGE_SIZE)
    }

    pub(crate) fn total_memory() -> u64 {
        // SAFETY: `sysconf` takes plain integers and returns the configured
        // value or -1 without dereferencing pointers.
        let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
        // SAFETY: same as above.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let pages = u64::try_from(pages).ok().filter(|&value| value > 0);
        let page_size = u64::try_from(page_size).ok().filter(|&value| value > 0);
        match (pages, page_size) {
            (Some(pages), Some(page_size)) => pages.saturating_mul(page_size),
            _ => 0,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn available_memory() -> u64 {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|contents| {
                contents.lines().find_map(|line| {
                    let (key, rest) = line.split_once(':')?;
                    if key.trim() != "MemAvailable" {
                        return None;
                    }
                    let kilobytes = rest.split_whitespace().next()?.parse::<u64>().ok()?;
                    Some(kilobytes.saturating_mul(1024))
                })
            })
            .unwrap_or(0)
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    pub(crate) fn available_memory() -> u64 {
        0
    }

    #[cfg(all(not(target_os = "linux"), target_vendor = "apple"))]
    #[expect(
        deprecated,
        reason = "libc points at the `mach2` crate for `mach_task_self`; the port is the \
                  process-wide constant behind the C macro, so one call does not justify the dependency"
    )]
    pub(crate) fn rss() -> u64 {
        // No `/proc` here; `task_info` on the current task reports the real current
        // resident size.
        // SAFETY: `mach_task_basic_info_data_t` is a plain-data struct for which
        // all-zero is a valid value.
        let mut info: libc::mach_task_basic_info_data_t = unsafe { std::mem::zeroed() };
        let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
        // SAFETY: `task_info` writes `mach_task_basic_info` into the zeroed buffer,
        // bounded by `count`; `mach_task_self` is always a valid port.
        let current_rss = unsafe {
            libc::task_info(
                libc::mach_task_self(),
                libc::MACH_TASK_BASIC_INFO,
                (&raw mut info).cast(),
                &raw mut count,
            )
        } == libc::KERN_SUCCESS;
        if current_rss {
            info.resident_size
        } else {
            // `task_info` on the current task cannot realistically fail; if it ever
            // does, fall back to `ru_maxrss` (bytes on macOS) — a high-water mark
            // rather than a fake zero.
            rusage().map_or(0, |usage| u64::try_from(usage.ru_maxrss).unwrap_or(0))
        }
    }

    #[cfg(all(not(target_os = "linux"), not(target_vendor = "apple")))]
    pub(crate) fn rss() -> u64 {
        // No `/proc` and no lightweight current-RSS call here; `ru_maxrss` (KiB) is a
        // high-water approximation of the resident size, not a fake zero.
        rusage().map_or(0, |usage| {
            u64::try_from(usage.ru_maxrss)
                .unwrap_or(0)
                .saturating_mul(1024)
        })
    }

    fn rusage() -> Result<libc::rusage, JsErrorBox> {
        // SAFETY: `rusage` is a plain-data struct for which all-zero is a valid value.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `getrusage` writes into the `rusage` supplied through the pointer.
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) } != 0 {
            let errno = io_error_to_uv(&std::io::Error::last_os_error());
            return Err(JsErrorBox::generic(errno.to_string()));
        }
        Ok(usage)
    }

    /// Converts a `timeval` to microseconds.
    ///
    /// `tv_usec` is `suseconds_t`, which is `i64` on Linux and `i32` on Apple platforms.
    const fn micros(time: libc::timeval) -> i64 {
        #[cfg(target_vendor = "apple")]
        let usec = time.tv_usec as i64;
        #[cfg(not(target_vendor = "apple"))]
        let usec = time.tv_usec;
        time.tv_sec * 1_000_000 + usec
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "JavaScript process.resourceUsage counters are IEEE 754 numbers"
    )]
    const fn to_number(value: i64) -> OpValue {
        OpValue::Number(value as f64)
    }

    pub(crate) fn cpu_usage() -> Result<String, JsErrorBox> {
        let usage = rusage()?;
        Ok(format!(
            "{}\0{}",
            micros(usage.ru_utime),
            micros(usage.ru_stime)
        ))
    }

    pub(crate) fn resource_usage() -> Result<OpValue, JsErrorBox> {
        let usage = rusage()?;
        let values: [i64; 16] = [
            micros(usage.ru_utime),
            micros(usage.ru_stime),
            usage.ru_maxrss,
            usage.ru_ixrss,
            usage.ru_idrss,
            usage.ru_isrss,
            usage.ru_minflt,
            usage.ru_majflt,
            usage.ru_nswap,
            usage.ru_inblock,
            usage.ru_oublock,
            usage.ru_msgsnd,
            usage.ru_msgrcv,
            usage.ru_nsignals,
            usage.ru_nvcsw,
            usage.ru_nivcsw,
        ];
        Ok(OpValue::Array(values.into_iter().map(to_number).collect()))
    }
}

/// Windows process layer: process times and memory counters through `windows-sys`.
#[cfg(windows)]
mod windows {
    use std::mem::{MaybeUninit, size_of};

    use thinpack_ops::{JsErrorBox, OpValue};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    pub(crate) fn umask(mask: i32) -> i32 {
        // The Windows CRT keeps the same file mode mask.
        unsafe extern "C" {
            fn _umask(mask: std::ffi::c_int) -> std::ffi::c_int;
        }
        // SAFETY: `_umask` sets the process mask and returns the previous value.
        unsafe {
            if mask >= 0 {
                _umask(mask)
            } else {
                let previous = _umask(0);
                _umask(previous);
                previous
            }
        }
    }

    pub(crate) fn ids() -> OpValue {
        // Node does not expose uid/gid on Windows.
        OpValue::Array(vec![OpValue::Number(0.0); 4])
    }

    fn memory_counters() -> Option<PROCESS_MEMORY_COUNTERS> {
        let mut counters = MaybeUninit::<PROCESS_MEMORY_COUNTERS>::uninit();
        let size = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).expect("struct fits in u32");
        // SAFETY: Win32 call with a correctly sized output buffer.
        let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), counters.as_mut_ptr(), size) };
        if ok == 0 {
            None
        } else {
            // SAFETY: the call succeeded, so the buffer is initialized.
            Some(unsafe { counters.assume_init() })
        }
    }

    pub(crate) fn rss() -> u64 {
        memory_counters().map_or(0, |counters| {
            u64::try_from(counters.WorkingSetSize).unwrap_or(u64::MAX)
        })
    }

    fn memory_status() -> Option<windows_sys::Win32::System::SystemInformation::MEMORYSTATUSEX> {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

        // SAFETY: `MEMORYSTATUSEX` is a plain-data struct for which all-zero is
        // a valid value before `dwLength` is set.
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = u32::try_from(size_of::<MEMORYSTATUSEX>()).expect("struct fits in u32");
        // SAFETY: `GlobalMemoryStatusEx` writes into the supplied, correctly
        // sized struct.
        if unsafe { GlobalMemoryStatusEx(&raw mut status) } == 0 {
            None
        } else {
            Some(status)
        }
    }

    pub(crate) fn total_memory() -> u64 {
        memory_status().map_or(0, |status| status.ullTotalPhys)
    }

    pub(crate) fn available_memory() -> u64 {
        memory_status().map_or(0, |status| status.ullAvailPhys)
    }

    /// User and kernel CPU time in microseconds, from `GetProcessTimes`.
    fn cpu_times() -> (u64, u64) {
        let mut creation = MaybeUninit::<FILETIME>::zeroed();
        let mut exit = MaybeUninit::<FILETIME>::zeroed();
        let mut kernel = MaybeUninit::<FILETIME>::zeroed();
        let mut user = MaybeUninit::<FILETIME>::zeroed();
        // SAFETY: Win32 call with valid out-pointers.
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                creation.as_mut_ptr(),
                exit.as_mut_ptr(),
                kernel.as_mut_ptr(),
                user.as_mut_ptr(),
            )
        };
        if ok == 0 {
            return (0, 0);
        }
        // SAFETY: the call succeeded, so every out-pointer is initialized.
        let (kernel, user) = unsafe { (kernel.assume_init(), user.assume_init()) };
        let ticks =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        // FILETIME counts 100 ns intervals; `process.cpuUsage()` reports microseconds.
        (ticks(user) / 10, ticks(kernel) / 10)
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "JavaScript process.resourceUsage counters are IEEE 754 numbers"
    )]
    const fn to_number(value: u64) -> OpValue {
        OpValue::Number(value as f64)
    }

    pub(crate) fn cpu_usage() -> Result<String, JsErrorBox> {
        let (user, system) = cpu_times();
        Ok(format!("{user}\0{system}"))
    }

    pub(crate) fn resource_usage() -> Result<OpValue, JsErrorBox> {
        let (user, system) = cpu_times();
        let counters = memory_counters();
        let max_rss = counters.map_or(0, |counters| {
            u64::try_from(counters.PeakWorkingSetSize / 1024).unwrap_or(u64::MAX)
        });
        let major_faults = counters.map_or(0, |counters| u64::from(counters.PageFaultCount));
        let mut values = [0_u64; 16];
        values[0] = user;
        values[1] = system;
        values[2] = max_rss;
        values[7] = major_faults;
        Ok(OpValue::Array(values.into_iter().map(to_number).collect()))
    }
}

#[cfg(unix)]
use unix as imp;
#[cfg(windows)]
use windows as imp;

pub(super) use imp::{available_memory, cpu_usage, ids, resource_usage, rss, total_memory, umask};

#[cfg(test)]
mod tests {
    use super::rss;

    #[test]
    fn current_process_rss_is_positive() {
        assert!(rss() > 0);
    }
}
